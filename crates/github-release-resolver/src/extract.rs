//! Safe archive extraction.
//!
//! Threat model: the archive is untrusted until its SHA-256 verifies, and
//! even a verified-but-hostile archive must not escape the destination.
//! Every entry is checked before anything is written:
//!
//! * absolute paths and `..` components are rejected;
//! * zip entry names must pass enclosed-name validation;
//! * symlinks/hardlinks must resolve (lexically) to a location inside the
//!   destination — outward-pointing links are rejected, as are device/fifo
//!   entries outright;
//! * nothing is ever written through a symlinked directory;
//! * setuid/setgid/sticky bits are stripped (modes masked to `0o777`);
//! * total decompressed bytes are capped ([`ExtractOptions`]) so a zip
//!   bomb fails closed instead of filling the disk.

use crate::error::{Error, Result};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    /// Cap on total decompressed bytes across all entries.
    pub max_total_bytes: u64,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        // Generous: the largest payloads this resolver handles extract to
        // well under 1 GiB. The cap exists to stop bombs, not to be tight.
        ExtractOptions {
            max_total_bytes: 8 * 1024 * 1024 * 1024,
        }
    }
}

pub fn is_archive_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".zip")
}

fn is_tar_gz(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".tar.gz") || l.ends_with(".tgz")
}
fn is_tar_xz(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".tar.xz") || l.ends_with(".txz")
}
fn is_zip(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".zip")
}

/// Validate an archive member path and return it as a clean relative path.
pub fn safe_rel_path(raw: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(Error::extraction(format!(
                    "archive entry escapes destination via '..': {}",
                    raw.display()
                )))
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(Error::extraction(format!(
                    "archive entry has absolute path: {}",
                    raw.display()
                )))
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Error::extraction(format!(
            "archive entry has empty path: {}",
            raw.display()
        )));
    }
    Ok(out)
}

/// Lexically resolve a symlink/hardlink target and require the result to
/// stay inside the destination. `base` is the link's parent directory
/// (relative, already validated) for symlinks, or empty for tar hardlinks
/// whose names are archive-root-relative.
pub fn resolve_link_target(base: &Path, target: &str) -> Result<PathBuf> {
    let t = target.trim();
    if t.is_empty() || t.starts_with('/') || t.starts_with('\\') {
        return Err(Error::extraction(format!(
            "link target is absolute or empty: {target:?}"
        )));
    }
    // Windows drive / UNC forms, even when extracted on Unix (the archive
    // may be reused on Windows later).
    let bytes = t.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(Error::extraction(format!(
            "link target has Windows drive prefix: {target:?}"
        )));
    }
    let mut stack: Vec<std::ffi::OsString> = base
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_os_string()),
            _ => None,
        })
        .collect();
    for comp in Path::new(t).components() {
        match comp {
            Component::Normal(n) => stack.push(n.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err(Error::extraction(format!(
                        "link target escapes destination: {target:?}"
                    )));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(Error::extraction(format!(
                    "link target is absolute: {target:?}"
                )))
            }
        }
    }
    if stack.is_empty() {
        return Err(Error::extraction(format!(
            "link target resolves to destination root: {target:?}"
        )));
    }
    Ok(stack.iter().collect())
}

fn ensure_parent_dir(dest: &Path, rel_parent: &Path) -> Result<PathBuf> {
    let mut cur = dest.to_path_buf();
    for comp in rel_parent.components() {
        let Component::Normal(name) = comp else {
            return Err(Error::extraction("invalid parent path"));
        };
        cur.push(name);
        match std::fs::symlink_metadata(&cur) {
            Ok(md) => {
                if md.file_type().is_symlink() {
                    return Err(Error::extraction(format!(
                        "refusing to write through symlinked directory: {}",
                        cur.display()
                    )));
                }
                if !md.is_dir() {
                    return Err(Error::extraction(format!(
                        "archive entry path collides with non-directory: {}",
                        cur.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur)
                    .map_err(|e| Error::extraction(format!("creating {}: {e}", cur.display())))?;
            }
            Err(e) => {
                return Err(Error::extraction(format!(
                    "inspecting {}: {e}",
                    cur.display()
                )))
            }
        }
    }
    Ok(cur)
}

fn apply_mode(path: &Path, mode: u32, is_dir: bool) -> Result<()> {
    // Mask to rwxrwxrwx: strips setuid/setgid/sticky regardless of source.
    let mut perm = mode & 0o777;
    if perm == 0 {
        perm = if is_dir { 0o755 } else { 0o644 };
    }
    if is_dir {
        // Force owner rwx during extraction: a read-only directory
        // entry (e.g. 0o555) would otherwise make creating its child
        // entries fail with EACCES before extraction finishes.
        perm |= 0o700;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(perm))
            .map_err(|e| Error::extraction(format!("setting mode on {}: {e}", path.display())))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, perm);
    }
    Ok(())
}

fn create_symlink(target: &str, link_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).map_err(|e| {
            Error::extraction(format!("creating symlink {}: {e}", link_path.display()))
        })
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link_path).map_err(|e| {
            Error::extraction(format!("creating symlink {}: {e}", link_path.display()))
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link_path);
        Err(Error::extraction(
            "symlinks unsupported on this platform".into(),
        ))
    }
}

struct CappedWriter<'a> {
    file: std::fs::File,
    total: &'a mut u64,
    max: u64,
}

impl Write for CappedWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() as u64 > self.max.saturating_sub(*self.total) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "extraction exceeds maximum total decompressed size",
            ));
        }
        let n = self.file.write(buf)?;
        *self.total += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn write_capped<R: Read>(
    reader: &mut R,
    out_path: &Path,
    mode: u32,
    total: &mut u64,
    max: u64,
) -> Result<()> {
    // A previous entry may have created a symlink at this exact path;
    // File::create would silently follow it and write through the link.
    // Reject instead — duplicate names are never a legitimate archive.
    match std::fs::symlink_metadata(out_path) {
        Ok(md) if md.file_type().is_symlink() => {
            return Err(Error::extraction(format!(
                "refusing to write through symlink entry: {}",
                out_path.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(Error::extraction(format!(
                "inspecting {}: {e}",
                out_path.display()
            )));
        }
    }
    let file = std::fs::File::create(out_path)
        .map_err(|e| Error::extraction(format!("creating {}: {e}", out_path.display())))?;
    let mut w = CappedWriter { file, total, max };
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| Error::extraction(format!("reading archive entry: {e}")))?;
        if n == 0 {
            break;
        }
        // write_all, not write: a short write must loop, never drop bytes.
        w.write_all(&buf[..n])
            .map_err(|e| Error::extraction(format!("writing {}: {e}", out_path.display())))?;
    }
    drop(w);
    apply_mode(out_path, mode, false)
}

/// Extract `archive` (format inferred from `asset_name`) into `dest`,
/// which must already exist. Returns total decompressed bytes.
pub fn extract_archive(
    archive: &Path,
    asset_name: &str,
    dest: &Path,
    opts: &ExtractOptions,
) -> Result<u64> {
    let file = std::fs::File::open(archive)
        .map_err(|e| Error::extraction(format!("opening {}: {e}", archive.display())))?;
    if is_zip(asset_name) {
        extract_zip(file, dest, opts)
    } else if is_tar_gz(asset_name) {
        let gz = flate2::read::GzDecoder::new(file);
        extract_tar(gz, dest, opts)
    } else if is_tar_xz(asset_name) {
        let xz = lzma_rust2::XzReader::new(file, true);
        extract_tar(xz, dest, opts)
    } else {
        Err(Error::extraction(format!(
            "unsupported archive format for asset {asset_name:?}"
        )))
    }
}

fn extract_tar<R: Read>(reader: R, dest: &Path, opts: &ExtractOptions) -> Result<u64> {
    let mut tar = tar::Archive::new(reader);
    let mut total: u64 = 0;
    for entry in tar
        .entries()
        .map_err(|e| Error::extraction(format!("reading tar: {e}")))?
    {
        let mut entry = entry.map_err(|e| Error::extraction(format!("reading tar entry: {e}")))?;
        let raw_path = entry
            .path()
            .map_err(|e| Error::extraction(format!("tar entry path: {e}")))?
            .into_owned();
        let rel = safe_rel_path(&raw_path)?;
        let header = entry.header();
        let entry_type = header.entry_type();
        let mode = header.mode().unwrap_or(0);
        let parent = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        match entry_type {
            tar::EntryType::Directory => {
                let dir = ensure_parent_dir(dest, &rel)?;
                apply_mode(&dir, mode, true)?;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let parent_dir = ensure_parent_dir(dest, &parent)?;
                let out = parent_dir.join(rel.file_name().unwrap());
                write_capped(&mut entry, &out, mode, &mut total, opts.max_total_bytes)?;
            }
            tar::EntryType::Symlink => {
                let target = header
                    .link_name()
                    .map_err(|e| Error::extraction(format!("tar symlink target: {e}")))?
                    .map(|t| t.to_string_lossy().into_owned())
                    .ok_or_else(|| Error::extraction("tar symlink without target"))?;
                resolve_link_target(&parent, &target)?;
                let parent_dir = ensure_parent_dir(dest, &parent)?;
                let out = parent_dir.join(rel.file_name().unwrap());
                create_symlink(&target, &out)?;
            }
            tar::EntryType::Link => {
                // Hardlink names are archive-root-relative.
                let target = header
                    .link_name()
                    .map_err(|e| Error::extraction(format!("tar hardlink target: {e}")))?
                    .map(|t| t.to_string_lossy().into_owned())
                    .ok_or_else(|| Error::extraction("tar hardlink without target"))?;
                let rel_target = resolve_link_target(Path::new(""), &target)?;
                let parent_dir = ensure_parent_dir(dest, &parent)?;
                let out = parent_dir.join(rel.file_name().unwrap());
                let source = dest.join(&rel_target);
                std::fs::hard_link(&source, &out).map_err(|e| {
                    Error::extraction(format!("creating hardlink {}: {e}", out.display()))
                })?;
            }
            other => {
                return Err(Error::extraction(format!(
                    "unsupported tar entry type {other:?} for {}",
                    rel.display()
                )));
            }
        }
    }
    Ok(total)
}

fn extract_zip<R: Read + std::io::Seek>(
    file: R,
    dest: &Path,
    opts: &ExtractOptions,
) -> Result<u64> {
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| Error::extraction(format!("opening zip archive: {e}")))?;
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| Error::extraction(format!("reading zip entry {i}: {e}")))?;
        let raw_name = entry.name().to_string();
        let enclosed = entry.enclosed_name().ok_or_else(|| {
            Error::extraction(format!("zip entry name escapes destination: {raw_name:?}"))
        })?;
        let rel = safe_rel_path(&enclosed)?;
        let parent = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let unix_mode = entry.unix_mode().unwrap_or(0);
        let is_symlink = entry.is_symlink();
        if entry.is_dir() {
            let dir = ensure_parent_dir(dest, &rel)?;
            apply_mode(&dir, unix_mode, true)?;
        } else if is_symlink {
            // Capped read: a symlink target is a path, never megabytes.
            // (Uncapped read_to_string here bypassed the size cap and
            // would happily allocate a whole decompression bomb.)
            const MAX_LINK_TARGET: u64 = 4096;
            let mut target_bytes = Vec::new();
            (&mut entry)
                .take(MAX_LINK_TARGET + 1)
                .read_to_end(&mut target_bytes)
                .map_err(|e| Error::extraction(format!("reading zip symlink target: {e}")))?;
            if target_bytes.len() as u64 > MAX_LINK_TARGET {
                return Err(Error::extraction(format!(
                    "zip symlink target exceeds {MAX_LINK_TARGET} bytes: {raw_name:?}"
                )));
            }
            let target_owned = String::from_utf8_lossy(&target_bytes).into_owned();
            let target = target_owned.trim();
            resolve_link_target(&parent, target)?;
            let parent_dir = ensure_parent_dir(dest, &parent)?;
            let out = parent_dir.join(rel.file_name().unwrap());
            create_symlink(target.trim(), &out)?;
        } else {
            let parent_dir = ensure_parent_dir(dest, &parent)?;
            let out = parent_dir.join(rel.file_name().unwrap());
            write_capped(
                &mut entry,
                &out,
                unix_mode,
                &mut total,
                opts.max_total_bytes,
            )?;
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn make_tar_gz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::default());
            let mut tb = tar::Builder::new(gz);
            for (name, data, mode) in entries {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(*mode);
                h.set_entry_type(tar::EntryType::Regular);
                tb.append_data(&mut h, *name, *data).unwrap();
            }
            tb.finish().unwrap();
        }
        buf
    }

    #[test]
    fn path_and_link_validation() {
        assert!(safe_rel_path(Path::new("a/b.txt")).is_ok());
        assert!(safe_rel_path(Path::new("../evil")).is_err());
        assert!(safe_rel_path(Path::new("/etc/passwd")).is_err());
        assert!(safe_rel_path(Path::new("a/../../evil")).is_err());
        // Inward symlink ok, outward rejected.
        assert!(resolve_link_target(Path::new("lib"), "../bin/tool").is_ok());
        assert!(resolve_link_target(Path::new("lib"), "../../etc/passwd").is_err());
        assert!(resolve_link_target(Path::new(""), "/etc/passwd").is_err());
        assert!(resolve_link_target(Path::new(""), "C:\\evil").is_err());
    }

    #[test]
    fn tar_gz_extract_and_mode_strip() {
        let root_dir = test_dir();
        let root = root_dir.path();
        let bytes = make_tar_gz(&[
            ("bin/tool", b"hello\n", 0o4755),
            ("readme.txt", b"hi", 0o644),
        ]);
        let archive = root.join("a.tar.gz");
        std::fs::write(&archive, &bytes).unwrap();
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        extract_archive(&archive, "a.tar.gz", &dest, &ExtractOptions::default()).unwrap();
        assert_eq!(std::fs::read(dest.join("bin/tool")).unwrap(), b"hello\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dest.join("bin/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o777,
                0o755,
                "setuid bit must be stripped, mode={mode:o}"
            );
        }
        // TempDir drop removes the tree.
    }

    /// Hand-craft a raw ustar block: the tar builder refuses to create
    /// `..` member names, which is exactly the hostile input we test.
    fn make_raw_tar_gz(name: &str, data: &[u8]) -> Vec<u8> {
        let mut tar = Vec::new();
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        let mode = b"0000644\0";
        header[100..108].copy_from_slice(mode);
        let size = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size.as_bytes());
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        for b in header.iter_mut().skip(148).take(8) {
            *b = b' ';
        }
        let sum: u32 = header.iter().map(|&b| b as u32).sum();
        let chksum = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(chksum.as_bytes());
        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.extend(std::iter::repeat_n(0u8, pad));
        tar.extend_from_slice(&[0u8; 1024]);
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            enc.write_all(&tar).unwrap();
            enc.finish().unwrap();
        }
        gz
    }

    #[test]
    fn tar_readonly_directory_still_extracts_children() {
        let root_dir = test_dir();
        let root = root_dir.path();
        let mut buf = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::default());
            let mut tb = tar::Builder::new(gz);
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o555);
            h.set_entry_type(tar::EntryType::Directory);
            tb.append_data(&mut h, "rodir", &[][..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_size(5);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            tb.append_data(&mut h, "rodir/inner.txt", &b"hello"[..])
                .unwrap();
            tb.finish().unwrap();
        }
        let archive = root.join("a.tar.gz");
        std::fs::write(&archive, buf).unwrap();
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        extract_archive(&archive, "a.tar.gz", &dest, &ExtractOptions::default()).unwrap();
        assert_eq!(
            std::fs::read(dest.join("rodir/inner.txt")).unwrap(),
            b"hello"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dest.join("rodir"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o700,
                0o700,
                "owner rwx must be forced so children can be created, mode={mode:o}"
            );
        }
    }

    #[test]
    fn tar_traversal_rejected() {
        let root_dir = test_dir();
        let root = root_dir.path();
        let bytes = make_raw_tar_gz("../evil.txt", b"x");
        let archive = root.join("a.tar.gz");
        std::fs::write(&archive, bytes).unwrap();
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        let err =
            extract_archive(&archive, "a.tar.gz", &dest, &ExtractOptions::default()).unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::Extraction);
        assert!(!root.join("evil.txt").exists());
        // TempDir drop removes the tree.
    }

    #[test]
    fn tar_symlink_escape_rejected() {
        let root_dir = test_dir();
        let root = root_dir.path();
        let mut buf = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::default());
            let mut tb = tar::Builder::new(gz);
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o777);
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_link_name("../../etc/passwd").unwrap();
            tb.append_data(&mut h, "evil-link", &[][..]).unwrap();
            tb.finish().unwrap();
        }
        let archive = root.join("a.tar.gz");
        std::fs::write(&archive, buf).unwrap();
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        assert!(extract_archive(&archive, "a.tar.gz", &dest, &ExtractOptions::default()).is_err());
        // TempDir drop removes the tree.
    }

    #[test]
    fn tar_symlink_then_regular_write_through_rejected() {
        let root_dir = test_dir();
        let root = root_dir.path();
        let mut buf = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::default());
            let mut tb = tar::Builder::new(gz);
            // Legit payload first.
            let mut h = tar::Header::new_gnu();
            h.set_size(8);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            tb.append_data(&mut h, "target.txt", &b"ORIGINAL"[..])
                .unwrap();
            // Inward-pointing symlink at `link`.
            let mut h = tar::Header::new_gnu();
            h.set_size(0);
            h.set_mode(0o777);
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_link_name("target.txt").unwrap();
            tb.append_data(&mut h, "link", &[][..]).unwrap();
            // Hostile second entry reusing the symlink name: must not
            // write through it into target.txt.
            let mut h = tar::Header::new_gnu();
            h.set_size(5);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            tb.append_data(&mut h, "link", &b"PWNED"[..]).unwrap();
            tb.finish().unwrap();
        }
        let archive = root.join("a.tar.gz");
        std::fs::write(&archive, buf).unwrap();
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        let err =
            extract_archive(&archive, "a.tar.gz", &dest, &ExtractOptions::default()).unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::Extraction);
        assert_eq!(std::fs::read(dest.join("target.txt")).unwrap(), b"ORIGINAL");
        // TempDir drop removes the tree.
    }

    #[test]
    fn zip_traversal_rejected() {
        let root_dir = test_dir();
        let root = root_dir.path();
        let archive = root.join("a.zip");
        {
            let f = std::fs::File::create(&archive).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../evil.txt", opts).unwrap();
            zw.write_all(b"x").unwrap();
            zw.finish().unwrap();
        }
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        assert!(extract_archive(&archive, "a.zip", &dest, &ExtractOptions::default()).is_err());
        assert!(!root.join("evil.txt").exists());
        // TempDir drop removes the tree.
    }

    #[test]
    fn decompression_bomb_capped() {
        let root_dir = test_dir();
        let root = root_dir.path();
        // 1 MiB of zeros compresses tiny; cap at 10 KiB must stop it.
        let bytes = make_tar_gz(&[("big.bin", &vec![0u8; 1024 * 1024], 0o644)]);
        let archive = root.join("a.tar.gz");
        std::fs::write(&archive, bytes).unwrap();
        let dest = root.join("out");
        std::fs::create_dir(&dest).unwrap();
        let opts = ExtractOptions {
            max_total_bytes: 10 * 1024,
        };
        let err = extract_archive(&archive, "a.tar.gz", &dest, &opts).unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::Extraction);
        // TempDir drop removes the tree.
    }
}

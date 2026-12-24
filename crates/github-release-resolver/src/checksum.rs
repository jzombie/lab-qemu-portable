//! SHA-256 helpers: hashing, digest normalization, and parsing of
//! checksum sidecars (`SHA256SUMS` files and `<asset>.sha256` files).

use crate::error::{Error, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex(&h.finalize())
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)
        .map_err(|e| Error::io(format!("opening {} for hashing: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| Error::io(format!("reading {} for hashing: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

/// Hash while copying `reader` to `writer`; returns the hex digest and the
/// number of bytes copied.
pub fn copy_and_hash<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<(String, u64)> {
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex(&h.finalize()), total))
}

pub fn hex_digest(bytes: impl AsRef<[u8]>) -> String {
    hex(bytes.as_ref())
}

/// Async streaming SHA-256 of a file (windows-headless `sha256_of` shape),
/// returning lowercase hex.
pub async fn sha256_file_async(path: &Path) -> Result<String> {
    use tokio::io::AsyncReadExt as _;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| Error::io(format!("opening {} for hashing: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| Error::io(format!("reading {} for hashing: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Normalize a GitHub asset `digest` field (`sha256:<hex>`) or a bare hex
/// string. Returns lowercase hex only when valid.
pub fn normalize_digest(digest: &str) -> Option<String> {
    let hex_part = digest.strip_prefix("sha256:").unwrap_or(digest);
    let lower = hex_part.trim().to_ascii_lowercase();
    if is_valid_sha256(&lower) {
        Some(lower)
    } else {
        None
    }
}

/// Parse a `<asset>.sha256` sidecar: the first 64-hex token in the text.
pub fn parse_sidecar(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let t = token.trim();
        if is_valid_sha256(t) {
            return Some(t.to_ascii_lowercase());
        }
    }
    None
}

/// Parse `SHA256SUMS`-style text (`<hex>  <name>` or `<hex> *<name>` per
/// line) and return the hash for `filename`, if present.
pub fn parse_sha256sums(text: &str, filename: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !is_valid_sha256(hash) {
            continue;
        }
        let name = name.strip_prefix('*').unwrap_or(name);
        let base = Path::new(name)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.to_string());
        if base == filename {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_normalization() {
        let h = "a".repeat(64);
        assert_eq!(
            normalize_digest(&format!("sha256:{h}")).as_deref(),
            Some(h.as_str())
        );
        assert_eq!(
            normalize_digest(&h.to_uppercase()).as_deref(),
            Some(h.as_str())
        );
        assert_eq!(normalize_digest("md5:abc"), None);
        assert_eq!(normalize_digest("short"), None);
    }

    #[test]
    fn sidecar_and_sums_parsing() {
        let h1 = "b".repeat(64);
        let h2 = "c".repeat(64);
        assert_eq!(
            parse_sidecar(&format!("{h1}  virtio-win.iso\n")).unwrap(),
            h1
        );
        let sums = format!("{h1}  qemu-portable-linux-x86_64-1.0.tar.xz\n{h2} *other.zip\n");
        assert_eq!(
            parse_sha256sums(&sums, "qemu-portable-linux-x86_64-1.0.tar.xz").unwrap(),
            h1
        );
        assert_eq!(parse_sha256sums(&sums, "other.zip").unwrap(), h2);
        assert_eq!(parse_sha256sums(&sums, "missing.bin"), None);
    }

    #[test]
    fn known_vector() {
        // sha256("abc") — FIPS 180-4 example.
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

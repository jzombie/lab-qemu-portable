#![no_main]

use github_release_resolver::extract::{extract_archive, ExtractOptions};
use libfuzzer_sys::fuzz_target;
use std::path::{Component, Path, PathBuf};

/// Walk `dir` (not following symlinks) collecting every entry path.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        out.push(p.clone());
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            walk(&p, out);
        }
    }
}

/// Lexically resolve `target` against `base` (both absolute here);
/// returns the normalized component stack.
fn lexical_stack(base: &Path, target: &Path) -> Vec<std::ffi::OsString> {
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    let mut parts: Vec<&Path> = vec![base];
    if !target.is_absolute() {
        parts.push(target);
    } else {
        stack.clear();
        parts = vec![target];
    }
    for part in parts {
        for c in part.components() {
            match c {
                Component::Normal(n) => stack.push(n.to_os_string()),
                Component::CurDir => {}
                Component::ParentDir => {
                    stack.pop();
                }
                Component::RootDir | Component::Prefix(_) => {}
            }
        }
    }
    stack
}

// Untrusted archive bytes -> safe extraction. Invariants:
// * never panics;
// * nothing is created beside the archive file and dest dir;
// * every extracted entry stays lexically inside dest;
// * every extracted symlink resolves lexically inside dest.
fuzz_target!(|data: &[u8]| {
    let Some((selector, bytes)) = data.split_first() else {
        return;
    };
    let asset = match selector % 3 {
        0 => "a.tar.gz",
        1 => "a.tar.xz",
        _ => "a.zip",
    };
    let dir = tempfile::tempdir().unwrap();
    // Canonicalize ONCE up front: on macOS $TMPDIR is a symlink
    // (/var -> /private/var), so mixing canonicalized and lexical
    // prefixes below would false-positive on valid inward symlinks.
    // All paths in this harness derive from the canonical root.
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let archive = root.join(asset);
    std::fs::write(&archive, bytes).unwrap();
    let dest = root.join("dest");
    std::fs::create_dir(&dest).unwrap();

    let opts = ExtractOptions {
        max_total_bytes: 1 << 20,
    };
    let _ = extract_archive(&archive, asset, &dest, &opts);

    // Confinement: the tempdir root may only contain the archive
    // file and the dest dir (extraction must not escape upwards).
    for entry in std::fs::read_dir(&root).unwrap().flatten() {
        let name = entry.file_name();
        assert!(
            name == asset || name == "dest",
            "extraction created unexpected entry at tempdir root: {name:?}"
        );
    }

    let dest_canon = std::fs::canonicalize(&dest).unwrap();
    let dest_stack: Vec<std::ffi::OsString> = dest_canon
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_os_string()),
            _ => None,
        })
        .collect();

    let mut entries = Vec::new();
    walk(&dest, &mut entries);
    for p in entries {
        // Lexical confinement of the entry path itself.
        let rel = p.strip_prefix(&dest).unwrap();
        for c in rel.components() {
            assert!(matches!(c, Component::Normal(_)), "escapee in dest: {p:?}");
        }
        let md = std::fs::symlink_metadata(&p).unwrap();
        if md.file_type().is_symlink() {
            let target = std::fs::read_link(&p).unwrap();
            let parent = p.parent().unwrap();
            let stack = lexical_stack(parent, &target);
            assert!(
                stack.len() >= dest_stack.len()
                    && stack[..dest_stack.len()] == dest_stack[..],
                "outward symlink {} -> {} escapes dest",
                p.display(),
                target.display()
            );
        }
    }
});

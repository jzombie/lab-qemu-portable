//! CLI integration tests: spawn the real binary against fabricated
//! caches/lockfiles (no network). Covers `--json` schemas for `paths`
//! and locked `resolve`, exit codes (0 / 3 resolution / 7 io), and the
//! `gh` namespace being present in help.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lab-qemu-resolver")
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn locked(file: &str) -> serde_json::Value {
    serde_json::json!({
        "file": file,
        "url": format!("https://example.invalid/{file}"),
        "size": 10,
        "sha256": "a".repeat(64),
    })
}

fn write_lock(dir: &Path) -> PathBuf {
    let lock = serde_json::json!({
        "version": 1,
        "repo": "jzombie/lab-qemu-portable",
        "components": {
            "qemu": {"tag": "qemu-v11.1.4-77", "targets": {
                "macos-arm64": locked("qemu-portable-macos-arm64-11.1.4.tar.gz"),
                "linux-x86_64": locked("qemu-portable-linux-x86_64-11.1.4.tar.xz"),
            }},
            "wimlib": {"tag": "wimlib-v1.14.5-62", "targets": {
                "macos-arm64": locked("wimlib-portable-macos-arm64-1.14.5.tar.gz"),
            }},
            "virtio-win": {"tag": "drivers-20261221", "targets": {"any": {
                "file": "virtio-win.iso", "url": "https://example.invalid/virtio-win.iso",
                "size": 10, "sha256": "b".repeat(64)
            }}},
        },
    });
    let path = dir.join("lab-qemu.lock.json");
    std::fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    path
}

fn fabricate_cache(root: &Path) {
    let qemu_bin = root.join("qemu-portable/qemu-v11.1.4-77/qemu-portable/bin");
    std::fs::create_dir_all(&qemu_bin).unwrap();
    std::fs::write(qemu_bin.join("qemu-system-aarch64"), b"x").unwrap();
    std::fs::write(qemu_bin.join("qemu-system-x86_64"), b"x").unwrap();
    std::fs::write(qemu_bin.join("qemu-img"), b"x").unwrap();
    let wim_bin = root.join("wimlib-portable/wimlib-v1.14.5-62/wimlib-portable/bin");
    std::fs::create_dir_all(&wim_bin).unwrap();
    std::fs::write(wim_bin.join("wimlib-imagex"), b"x").unwrap();
    let virtio = root.join("virtio-win/drivers-20261221");
    std::fs::create_dir_all(&virtio).unwrap();
    std::fs::write(virtio.join("virtio-win.iso"), b"x").unwrap();
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(args: &[&str]) -> Out {
    let o = Command::new(bin())
        .args(args)
        .env_remove("LAB_QEMU_CACHE_DIR")
        .output()
        .unwrap();
    Out {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

#[test]
fn help_lists_profile_and_gh_commands() {
    let o = run(&["--help"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    for needle in ["resolve", "fetch", "verify", "lock", "paths", "gh"] {
        assert!(
            o.stdout.contains(needle),
            "help missing {needle}:\n{}",
            o.stdout
        );
    }
}

#[test]
fn paths_json_schema_and_missing_exit_code() {
    let dir = tempdir();
    let dir = dir.path();
    let cache = dir.join("cache");
    let lock = write_lock(dir);
    fabricate_cache(&cache);
    let lock_s = lock.to_string_lossy().into_owned();
    let cache_s = cache.to_string_lossy().into_owned();

    let o = run(&[
        "paths",
        "--json",
        "-q",
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &lock_s,
        "--target",
        "linux-x86_64",
    ]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert!(v["qemu_system"]
        .as_str()
        .unwrap()
        .ends_with("qemu-system-x86_64"));
    assert!(v["qemu_img"].as_str().unwrap().ends_with("qemu-img"));
    // wimlib-imagex sentinel is target-named for linux too.
    assert!(v["wimlib_imagex"]
        .as_str()
        .unwrap()
        .ends_with("wimlib-imagex"));
    assert!(v["virtio_iso"]
        .as_str()
        .unwrap()
        .ends_with("virtio-win.iso"));

    // Empty cache: stable JSON with nulls, exit 7 (io/cache).
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let empty_s = empty.to_string_lossy().into_owned();
    let o = run(&[
        "paths",
        "--json",
        "-q",
        "--cache-dir",
        &empty_s,
        "--lockfile",
        &lock_s,
        "--target",
        "linux-x86_64",
    ]);
    assert_eq!(o.code, 7, "stderr: {}", o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert!(v["qemu_system"].is_null());
    // TempDir drop removes the tree.
}

#[test]
fn locked_resolve_offline_and_missing_target_fails_closed() {
    let dir = tempdir();
    let dir = dir.path();
    let cache = dir.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let lock = write_lock(dir);
    let lock_s = lock.to_string_lossy().into_owned();
    let cache_s = cache.to_string_lossy().into_owned();

    let o = run(&[
        "resolve",
        "qemu",
        "--locked",
        "--json",
        "-q",
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &lock_s,
        "--target",
        "macos-arm64",
    ]);
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["tag"], "qemu-v11.1.4-77");
    assert_eq!(v["checksum_source"], "lock");
    assert_eq!(v["sha256"], "a".repeat(64));

    // wimlib has no windows-aarch64 lock entry: resolution exit 3.
    let o = run(&[
        "resolve",
        "wimlib",
        "--locked",
        "--json",
        "-q",
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &lock_s,
        "--target",
        "windows-aarch64",
    ]);
    assert_eq!(o.code, 3, "stdout: {} stderr: {}", o.stdout, o.stderr);

    // TempDir drop removes the tree.
}

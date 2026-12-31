//! CLI integration tests: spawn the real binary against fabricated
//! caches/lockfiles (no network). Covers `--json` schemas for `paths`
//! and locked `resolve`, exit codes (0 / 3 resolution / 7 io), and the
//! `gh` namespace being present in help.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lab-qemu-resolver")
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn entry(tag: &str, asset: &str, sha: char) -> serde_json::Value {
    serde_json::json!({
        "repo": "jzombie/lab-qemu-portable",
        "tag": tag,
        "asset": asset,
        "url": format!("https://example.invalid/{asset}"),
        "size": 10,
        "sha256": sha.to_string().repeat(64),
    })
}

fn entry_key(tag: &str, asset: &str) -> String {
    format!("jzombie/lab-qemu-portable@{tag}/{asset}")
}

fn write_lock(dir: &Path) -> PathBuf {
    let mut entries = serde_json::Map::new();
    for (tag, asset, sha) in [
        (
            "qemu-v11.1.4-77",
            "qemu-portable-macos-arm64-11.1.4.tar.gz",
            'a',
        ),
        (
            "qemu-v11.1.4-77",
            "qemu-portable-linux-x86_64-11.1.4.tar.xz",
            'a',
        ),
        (
            "wimlib-v1.14.5-62",
            "wimlib-portable-macos-arm64-1.14.5.tar.gz",
            'a',
        ),
        ("drivers-20261221", "virtio-win.iso", 'b'),
    ] {
        entries.insert(entry_key(tag, asset), entry(tag, asset, sha));
    }
    let lock = serde_json::json!({ "version": 1, "entries": entries });
    let path = dir.join("lab-qemu.lock.json");
    std::fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    path
}

fn fabricate_cache(root: &Path) {
    // Per-target dest dirs: <group>/<tag>/<target>/…
    let qemu_bin = root.join("qemu-portable/qemu-v11.1.4-77/macos-arm64/qemu-portable/bin");
    std::fs::create_dir_all(&qemu_bin).unwrap();
    std::fs::write(qemu_bin.join("qemu-system-aarch64"), b"x").unwrap();
    std::fs::write(qemu_bin.join("qemu-img"), b"x").unwrap();
    let qemu_bin_linux = root.join("qemu-portable/qemu-v11.1.4-77/linux-x86_64/qemu-portable/bin");
    std::fs::create_dir_all(&qemu_bin_linux).unwrap();
    std::fs::write(qemu_bin_linux.join("qemu-system-x86_64"), b"x").unwrap();
    std::fs::write(qemu_bin_linux.join("qemu-img"), b"x").unwrap();
    let wim_bin = root.join("wimlib-portable/wimlib-v1.14.5-62/linux-x86_64/wimlib-portable/bin");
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
        .env_remove("LAB_QEMU_LOCKFILE")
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
    for needle in ["resolve", "fetch", "verify", "lock", "paths", "list", "gh"] {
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
    // wimlib-imagex is target-named for linux too.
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

    // --locked + --pin conflict: usage exit 2, never a live lookup.
    let o = run(&[
        "resolve",
        "qemu",
        "--locked",
        "--pin",
        "qemu-v11.1.4-77",
        "-q",
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &lock_s,
        "--target",
        "macos-arm64",
    ]);
    assert_eq!(o.code, 2, "stdout: {} stderr: {}", o.stdout, o.stderr);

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

/// Minimal loopback GitHub-API stub: one release whose sole asset
/// carries an API digest (so `resolve --pin` needs no download).
fn start_loopback_api() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let base_for_thread = base.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let base = base_for_thread.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = if path.starts_with("/repos/") {
                    format!(
                        r#"[{{"tag_name":"qemu-v99.0.1","draft":false,"prerelease":false,"published_at":"2026-01-01T00:00:00Z","assets":[{{"name":"qemu-portable-linux-x86_64-99.0.1.tar.xz","size":123,"browser_download_url":"{base}/dl/qemu.tar.gz","digest":"sha256:{}"}}]}}]"#,
                        "a".repeat(64)
                    )
                    .into_bytes()
                } else {
                    b"nope".to_vec()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    base
}

#[test]
fn live_resolve_pin_via_loopback_exercises_ctx_client() {
    let base = start_loopback_api();
    let dir = tempdir();
    let dir = dir.path();
    let cache = dir.join("cache");
    let cache_s = cache.to_string_lossy().into_owned();
    let lock_s = dir.join("absent.lock.json").to_string_lossy().into_owned();

    let o = run(&[
        "--api-base-url",
        &base,
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &lock_s,
        "--target",
        "linux-x86_64",
        "resolve",
        "qemu",
        "--pin",
        "qemu-v99.0.1",
        "--json",
        "-q",
    ]);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["tag"], "qemu-v99.0.1");
    assert_eq!(v["file"], "qemu-portable-linux-x86_64-99.0.1.tar.xz");
    assert_eq!(v["sha256"], "a".repeat(64));
    assert_eq!(v["checksum_source"], "api-digest");
    // The binary built its client through Ctx::client: a persistent
    // reqwest-drive store (native sidecar lock file included) now
    // exists under the explicit --cache-dir.
    assert!(cache.join("reqwest-drive/cache_storage.bin").is_file());
    assert!(cache.join("reqwest-drive/cache_storage.bin.lock").is_file());
    // TempDir drop removes the tree.
}

/// `list` (alias `releases`) enumerates live releases newest-first
/// with the stable --json shape, filters by component stream, and
/// rejects `--locked` (listing is inherently an API call). `gh list`
/// does the same for an arbitrary repo.
#[test]
fn list_releases_via_loopback() {
    let base = start_loopback_api();
    let dir = tempdir();
    let cache_s = dir.path().join("cache").to_string_lossy().into_owned();
    let globals: &[&str] = &[
        "--api-base-url",
        &base,
        "--cache-dir",
        &cache_s,
        "--target",
        "linux-x86_64",
    ];

    let mut args: Vec<&str> = globals.to_vec();
    args.extend(["list", "qemu", "--json", "-q"]);
    let o = run(&args);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["repo"], "jzombie/lab-qemu-portable");
    let releases = v["releases"].as_array().unwrap();
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0]["tag"], "qemu-v99.0.1");
    assert_eq!(releases[0]["published_at"], "2026-01-01T00:00:00Z");
    assert_eq!(releases[0]["draft"], false);
    assert_eq!(releases[0]["prerelease"], false);
    assert_eq!(
        releases[0]["assets"][0]["name"],
        "qemu-portable-linux-x86_64-99.0.1.tar.xz"
    );
    assert_eq!(releases[0]["assets"][0]["sha256"], "a".repeat(64));

    // Stream filter: the qemu release does not match wimlib-v*.
    let mut args: Vec<&str> = globals.to_vec();
    args.extend(["list", "wimlib", "--json", "-q"]);
    let o = run(&args);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["releases"].as_array().unwrap().len(), 0);

    // Alias + plain-text rendering.
    let mut args: Vec<&str> = globals.to_vec();
    args.extend(["releases", "qemu", "-q"]);
    let o = run(&args);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    assert!(
        o.stdout.contains(&format!(
            "qemu-v99.0.1  2026-01-01T00:00:00Z\n  qemu-portable-linux-x86_64-99.0.1.tar.xz  sha256:{}  123 B",
            "a".repeat(64)
        )),
        "stdout: {}",
        o.stdout
    );

    // --locked contradicts a live listing: usage exit 2.
    let mut args: Vec<&str> = globals.to_vec();
    args.extend(["list", "qemu", "--locked", "-q"]);
    let o = run(&args);
    assert_eq!(o.code, 2, "stdout: {} stderr: {}", o.stdout, o.stderr);

    // Generic passthrough.
    let mut args: Vec<&str> = globals.to_vec();
    args.extend(["gh", "list", "someowner/somerepo", "--json", "-q"]);
    let o = run(&args);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["repo"], "someowner/somerepo");
    assert_eq!(v["releases"][0]["tag"], "qemu-v99.0.1");
    // TempDir drop removes the tree.
}

/// Loopback stub returning interleaved streams newest-first by date
/// (unrelated newest overall), for the grouped human `list` layout.
fn start_grouping_loopback_api() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let body = serde_json::json!([
        {
            "tag_name": "unrelated-v9", "draft": false, "prerelease": false,
            "published_at": "2026-04-01T00:00:00Z", "assets": []
        },
        {
            "tag_name": "wimlib-v2.0.0", "name": "wimlib 2", "draft": false,
            "prerelease": true, "published_at": "2026-03-01T00:00:00Z",
            "assets": [{
                "name": "wimlib-portable-linux-x86_64-2.0.0.tar.xz",
                "size": 1048576,
                "browser_download_url": "http://fixture/dl/wimlib.tar.xz",
                "digest": format!("sha256:{}", "c".repeat(64))
            }]
        },
        {
            "tag_name": "qemu-v2.0.0", "name": "QEMU 2", "draft": false,
            "prerelease": false, "published_at": "2026-02-01T00:00:00Z",
            "assets": [
                {
                    "name": "qemu-b.tar.xz", "size": 2048,
                    "browser_download_url": "http://fixture/dl/qemu-b.tar.xz",
                    "digest": format!("sha256:{}", "b".repeat(64))
                },
                {
                    "name": "qemu-a.tar.xz", "size": 512,
                    "browser_download_url": "http://fixture/dl/qemu-a.tar.xz"
                }
            ]
        },
        {
            "tag_name": "drivers-20260101", "draft": true, "prerelease": false,
            "published_at": "2026-01-01T00:00:00Z",
            "assets": [{
                "name": "virtio-win.iso", "size": 1073741824,
                "browser_download_url": "http://fixture/dl/virtio-win.iso",
                "digest": format!("sha256:{}", "d".repeat(64))
            }]
        }
    ])
    .to_string()
    .into_bytes();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let body = body.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = if path.starts_with("/repos/") {
                    body
                } else {
                    b"nope".to_vec()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    base
}

/// Bare human `list`: releases grouped by stream (qemu, wimlib,
/// virtio-win, other) regardless of date, each block carrying the
/// release name and one name-sorted line per asset with SHA-256.
#[test]
fn list_human_output_groups_by_stream_with_sha256() {
    let base = start_grouping_loopback_api();
    let dir = tempdir();
    let cache_s = dir.path().join("cache").to_string_lossy().into_owned();
    let o = run(&[
        "--api-base-url",
        &base,
        "--cache-dir",
        &cache_s,
        "--target",
        "linux-x86_64",
        "list",
        "-q",
    ]);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let pos = |needle: &str| {
        o.stdout
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} missing in stdout: {}", o.stdout))
    };
    // Group order beats global date order (unrelated-v9 is newest).
    assert!(pos("qemu (qemu-v*):") < pos("wimlib (wimlib-v*):"));
    assert!(pos("wimlib (wimlib-v*):") < pos("virtio-win (drivers-*):"));
    assert!(pos("virtio-win (drivers-*):") < pos("other:"));
    assert!(pos("other:") < pos("unrelated-v9"));
    // Release block: tag line, name line, name-sorted asset lines with
    // SHA-256 (or <none>) and size.
    assert!(o.stdout.contains(&format!(
        "qemu-v2.0.0  2026-02-01T00:00:00Z\n  name: QEMU 2\n  qemu-a.tar.xz  sha256:<none>  512 B\n  qemu-b.tar.xz  sha256:{}  2.0 KB",
        "b".repeat(64)
    )));
    assert!(o.stdout.contains(&format!(
        "wimlib-v2.0.0  2026-03-01T00:00:00Z [prerelease]\n  name: wimlib 2\n  wimlib-portable-linux-x86_64-2.0.0.tar.xz  sha256:{}  1.0 MB",
        "c".repeat(64)
    )));
    assert!(o
        .stdout
        .contains("drivers-20260101  2026-01-01T00:00:00Z [draft]"));
    assert!(o.stdout.contains("  (no assets)"));

    // Generic `gh list` on an arbitrary repo must not apply the
    // profile stream grouping: flat newest-first order (the stub
    // returns unrelated, wimlib, qemu, drivers in that order) and
    // none of the lab-qemu-portable stream headers.
    let o = run(&[
        "--api-base-url",
        &base,
        "--cache-dir",
        &cache_s,
        "--target",
        "linux-x86_64",
        "gh",
        "list",
        "someowner/somerepo",
        "-q",
    ]);
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let pos = |needle: &str| {
        o.stdout
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} missing in stdout: {}", o.stdout))
    };
    assert!(pos("unrelated-v9") < pos("wimlib-v2.0.0"));
    assert!(pos("wimlib-v2.0.0") < pos("qemu-v2.0.0"));
    assert!(pos("qemu-v2.0.0") < pos("drivers-20260101"));
    for header in [
        "qemu (qemu-v*):",
        "wimlib (wimlib-v*):",
        "virtio-win (drivers-*):",
        "other:",
    ] {
        assert!(
            !o.stdout.contains(header),
            "gh list leaked stream header {header:?}: {}",
            o.stdout
        );
    }
    // TempDir drop removes the tree.
}

fn run_in(dir: &Path, args: &[&str]) -> Out {
    let o = Command::new(bin())
        .args(args)
        .current_dir(dir)
        .env_remove("LAB_QEMU_CACHE_DIR")
        .env_remove("LAB_QEMU_LOCKFILE")
        .output()
        .unwrap();
    Out {
        code: o.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// No --lockfile, nothing in CWD, nothing in the cache root: the
/// embedded tested pins apply (zero API calls), and no lockfile is
/// materialized anywhere.
#[test]
fn embedded_lock_used_when_no_lockfile_anywhere() {
    let dir = tempdir();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let cache = dir.path().join("cache");
    let cache_s = cache.to_string_lossy().into_owned();
    let o = run_in(
        &cwd,
        &[
            "resolve",
            "qemu",
            "--json",
            "-q",
            "--cache-dir",
            &cache_s,
            "--target",
            "macos-arm64",
        ],
    );
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["checksum_source"], "lock");
    assert_eq!(v["tag"], "qemu-v11.1.4-77");
    assert!(!cwd.join("lab-qemu.lock.json").exists());
    assert!(!cache.join("lab-qemu.lock.json").exists());
}

/// `<cache_root>/lab-qemu.lock.json` (tier 2) wins over the embedded
/// pins (tier 3) when no explicit --lockfile is given.
#[test]
fn cache_lockfile_takes_precedence_over_embedded() {
    let dir = tempdir();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let custom = serde_json::json!({
        "version": 1,
        "entries": {
            (entry_key("qemu-v0.0.1-1", "qemu-portable-macos-arm64-0.0.1.tar.gz")): {
                "repo": "jzombie/lab-qemu-portable", "tag": "qemu-v0.0.1-1",
                "asset": "qemu-portable-macos-arm64-0.0.1.tar.gz", "url": "https://example.invalid/qemu-portable-macos-arm64-0.0.1.tar.gz",
                "size": 1, "sha256": "c".repeat(64),
            }
        },
    });
    std::fs::write(
        cache.join("lab-qemu.lock.json"),
        serde_json::to_string_pretty(&custom).unwrap(),
    )
    .unwrap();
    let cache_s = cache.to_string_lossy().into_owned();
    let o = run_in(
        &cwd,
        &[
            "resolve",
            "qemu",
            "--json",
            "-q",
            "--cache-dir",
            &cache_s,
            "--target",
            "macos-arm64",
        ],
    );
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["tag"], "qemu-v0.0.1-1");
}

#[test]
fn fetch_all_with_component_is_usage_error() {
    let dir = tempdir();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let cache_s = dir.path().join("cache").to_string_lossy().into_owned();
    let o = run_in(
        &cwd,
        &["fetch", "--all", "qemu", "-q", "--cache-dir", &cache_s],
    );
    assert_eq!(o.code, 2, "stdout: {} stderr: {}", o.stdout, o.stderr);
}

/// Loopback releases API serving one qemu release with all five
/// target assets, each carrying an API digest (so `lock --update`
/// needs no downloads). Used by the bootstrap test below.
fn start_loopback_releases_api() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let asset_names = [
        "qemu-portable-linux-x86_64-99.0.1.tar.xz",
        "qemu-portable-linux-aarch64-99.0.1.tar.xz",
        "qemu-portable-macos-arm64-99.0.1.tar.gz",
        "qemu-portable-win-x64-UCRT64-99.0.1.zip",
        "qemu-portable-win-arm64-CLANGARM64-99.0.1.zip",
    ];
    let assets: Vec<serde_json::Value> = asset_names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            serde_json::json!({
                "name": name,
                "size": 123,
                "browser_download_url": format!("https://example.invalid/{name}"),
                "digest": format!("sha256:{:064x}", i + 1),
            })
        })
        .collect();
    let release = serde_json::json!([{
        "tag_name": "qemu-v99.0.1-1",
        "draft": false,
        "prerelease": false,
        "published_at": "2026-01-01T00:00:00Z",
        "assets": assets,
    }]);
    let body = serde_json::to_string(&release).unwrap().into_bytes();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let body = body.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    base
}

/// SEV-1 regression: `lock --update --lockfile <not-yet-existing>`
/// must bootstrap a new lockfile (seeded from the embedded pins for
/// unmentioned components), not fail the strict explicit-load.
#[test]
fn lock_update_creates_missing_explicit_lockfile() {
    let base = start_loopback_releases_api();
    let dir = tempdir();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let cache_s = dir.path().join("cache").to_string_lossy().into_owned();
    let new_lock = dir.path().join("sub").join("lab-qemu.lock.json");
    let new_lock_s = new_lock.to_string_lossy().into_owned();
    let o = run_in(
        &cwd,
        &[
            "--api-base-url",
            &base,
            "--cache-dir",
            &cache_s,
            "--target",
            "linux-x86_64",
            "lock",
            "--update",
            "qemu",
            "--lockfile",
            &new_lock_s,
            "--json",
            "-q",
        ],
    );
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    assert!(
        new_lock.is_file(),
        "lockfile was not created at {new_lock_s}"
    );
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&new_lock).unwrap()).unwrap();
    let keys: Vec<&str> = v["entries"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert!(
        keys.iter().any(|k| k.contains("@qemu-v99.0.1-1/")),
        "{keys:?}"
    );
    // Unmentioned components are seeded from the embedded pins.
    assert!(
        keys.iter().any(|k| k.contains("@wimlib-v1.14.5-62/")),
        "{keys:?}"
    );
    assert!(
        keys.iter()
            .any(|k| k.contains("@drivers-20261221/virtio-win.iso")),
        "{keys:?}"
    );
}

/// SEV-3 regression: a locked read with an explicit `--lockfile`
/// must not perform cache-root discovery (no `cache:` announcement
/// on stderr, no --cache-dir needed).
#[test]
fn locked_resolve_explicit_lockfile_skips_cache_discovery() {
    let dir = tempdir();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let lock = write_lock(dir.path());
    let lock_s = lock.to_string_lossy().into_owned();
    let o = run_in(
        &cwd,
        &[
            "resolve",
            "qemu",
            "--locked",
            "--json",
            "--lockfile",
            &lock_s,
            "--target",
            "macos-arm64",
        ],
    );
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    assert!(
        !o.stderr.contains("cache:"),
        "explicit lockfile read announced a cache root: {}",
        o.stderr
    );
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(v["tag"], "qemu-v11.1.4-77");
}

/// SEV-4 regression: `paths` with a missing/corrupt explicit
/// `--lockfile` fails closed (resolution exit 3) instead of silently
/// falling back to scanning cached tags.
#[test]
fn paths_missing_or_corrupt_explicit_lockfile_fails_closed() {
    let dir = tempdir();
    let cache = dir.path().join("cache");
    fabricate_cache(&cache);
    let cache_s = cache.to_string_lossy().into_owned();

    let missing_s = dir
        .path()
        .join("does-not-exist.lock.json")
        .to_string_lossy()
        .into_owned();
    let o = run(&[
        "paths",
        "-q",
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &missing_s,
        "--target",
        "linux-x86_64",
    ]);
    assert_eq!(o.code, 3, "stdout: {} stderr: {}", o.stdout, o.stderr);

    let corrupt = dir.path().join("corrupt.lock.json");
    std::fs::write(&corrupt, b"not json").unwrap();
    let corrupt_s = corrupt.to_string_lossy().into_owned();
    let o = run(&[
        "paths",
        "-q",
        "--cache-dir",
        &cache_s,
        "--lockfile",
        &corrupt_s,
        "--target",
        "linux-x86_64",
    ]);
    assert_eq!(o.code, 3, "stdout: {} stderr: {}", o.stdout, o.stderr);
}

/// Build a minimal qemu-portable tar.gz (extracted binaries at the
/// layout `locate_in_dest` expects) served by the download stub.
fn make_qemu_tar_gz(system_bin: &str) -> (Vec<u8>, String) {
    use sha2::{Digest, Sha256};
    let mut gz: Vec<u8> = Vec::new();
    {
        let enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);
        for name in [
            format!("qemu-portable/bin/{system_bin}"),
            "qemu-portable/bin/qemu-img".to_string(),
        ] {
            let data: &[u8] = b"x";
            let mut header = tar::Header::new_gnu();
            header.set_path(&name).unwrap();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, name, data).unwrap();
        }
        tar.finish().unwrap();
        let enc = tar.into_inner().unwrap();
        enc.finish().unwrap();
    }
    let sha: String = Sha256::digest(&gz)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    (gz, sha)
}

/// Loopback download server: serves `archive` at any `/dl/qemu*`
/// path, 404s everything else, and records every requested path.
fn start_loopback_download_server(
    archive: Vec<u8>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let requests_thread = requests.clone();
    let archive = std::sync::Arc::new(archive);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let requests = requests_thread.clone();
            let archive = archive.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                requests.lock().unwrap().push(path.clone());
                let (status, body): (&str, Vec<u8>) = if path.starts_with("/dl/qemu") {
                    ("200 OK", archive.to_vec())
                } else {
                    ("404 Not Found", b"nope".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    (base, requests)
}

/// Directive: bare `fetch` (locked, no component, no `--all`) must
/// download qemu only — no wimlib or virtio-win requests at all.
#[test]
fn bare_fetch_downloads_only_qemu() {
    let (archive, sha) = make_qemu_tar_gz("qemu-system-aarch64");
    let (base, requests) = start_loopback_download_server(archive.clone());
    let dir = tempdir();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let cache = dir.path().join("cache");
    let cache_s = cache.to_string_lossy().into_owned();
    // Wimlib's URL also points at the stub, so any stray request is recorded.
    let mut entries = serde_json::Map::new();
    let mut stub_entry = entry(
        "wimlib-v99.0.1-1",
        "wimlib-portable-macos-arm64-99.0.1.tar.gz",
        'a',
    );
    stub_entry["url"] = serde_json::Value::String(format!(
        "{base}/dl/wimlib-portable-macos-arm64-99.0.1.tar.gz"
    ));
    entries.insert(
        entry_key(
            "wimlib-v99.0.1-1",
            "wimlib-portable-macos-arm64-99.0.1.tar.gz",
        ),
        stub_entry,
    );
    entries.insert(
        entry_key("qemu-v99.0.1-1", "qemu-portable-macos-arm64-99.0.1.tar.gz"),
        serde_json::json!({
            "repo": "jzombie/lab-qemu-portable", "tag": "qemu-v99.0.1-1",
            "asset": "qemu-portable-macos-arm64-99.0.1.tar.gz",
            "url": format!("{base}/dl/qemu-portable-macos-arm64-99.0.1.tar.gz"),
            "size": archive.len(),
            "sha256": sha,
        }),
    );
    entries.insert(
        entry_key("drivers-20261221", "virtio-win.iso"),
        serde_json::json!({
            "repo": "jzombie/lab-qemu-portable", "tag": "drivers-20261221",
            "asset": "virtio-win.iso",
            "url": format!("{base}/dl/virtio-win.iso"),
            "size": 1,
            "sha256": "c".repeat(64),
        }),
    );
    let lock = serde_json::json!({ "version": 1, "entries": entries });
    let lock_path = dir.path().join("lab-qemu.lock.json");
    std::fs::write(&lock_path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    let lock_s = lock_path.to_string_lossy().into_owned();

    let o = run_in(
        &cwd,
        &[
            "fetch",
            "--json",
            "-q",
            "--cache-dir",
            &cache_s,
            "--lockfile",
            &lock_s,
            "--target",
            "macos-arm64",
        ],
    );
    assert_eq!(o.code, 0, "stdout: {} stderr: {}", o.stdout, o.stderr);
    let v: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    let artifacts = v["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0]["component"], "qemu");
    assert!(v["paths"]["qemu_system"]
        .as_str()
        .unwrap()
        .ends_with("qemu-system-aarch64"));

    let seen = requests.lock().unwrap().join("\n");
    assert!(
        seen.contains("/dl/qemu"),
        "qemu download never requested; requests:\n{seen}"
    );
    assert!(
        !seen.contains("wimlib"),
        "bare fetch requested wimlib:\n{seen}"
    );
    assert!(
        !seen.contains("virtio"),
        "bare fetch requested virtio-win:\n{seen}"
    );
}

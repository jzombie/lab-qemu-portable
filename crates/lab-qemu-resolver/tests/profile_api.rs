//! Library-level profile tests against fabricated caches (zero network):
//! kept-archive verification (archive required), virtio file
//! hashing, and versioned-layout path location.

use lab_qemu_resolver::{
    asset_pattern, cache_root_at, dest_dir, locate_paths, verify_locked, Component, HostTarget,
    LockEntry, Lockfile, RELEASE_REPO,
};
use std::path::Path;

// sha256("abc")
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn entry(tag: &str, asset: &str, sha: &str) -> LockEntry {
    LockEntry {
        repo: RELEASE_REPO.into(),
        tag: tag.into(),
        asset: asset.into(),
        url: format!("https://example.invalid/{asset}"),
        size: 3,
        sha256: sha.into(),
    }
}

fn lock() -> Lockfile {
    let mut lock = Lockfile::new();
    lock.put(entry(
        "qemu-v11.1.4-77",
        "qemu-portable-macos-arm64-11.1.4.tar.gz",
        ABC_SHA256,
    ));
    lock.put(entry(
        "wimlib-v1.14.5-62",
        "wimlib-portable-macos-arm64-1.14.5.tar.gz",
        ABC_SHA256,
    ));
    lock.put(entry("drivers-20261221", "virtio-win.iso", ABC_SHA256));
    lock
}

/// Realistic asset file name for a component+target (the profile
/// asset pattern with the version filled in), so locked lookup by
/// pattern finds it.
fn patterned_file(component: Component, target: HostTarget, version: &str) -> Option<String> {
    asset_pattern(component, target).map(|p| p.replace('*', version))
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn verify_locked_ok_then_mismatch() {
    let dir = tempdir();
    let dir = dir.path();
    let root = cache_root_at(dir);
    let lock = lock();

    // qemu: kept archive (hash-verified) + marker + binaries, under
    // the per-target dest dir.
    let qemu_dest = dir.join("qemu-portable/qemu-v11.1.4-77/macos-arm64");
    write(
        &qemu_dest.join(".artifact/qemu-portable-macos-arm64-11.1.4.tar.gz"),
        b"abc",
    );
    write(
        &qemu_dest.join(".github-release-resolver.json"),
        format!(r#"{{"sha256":"{ABC_SHA256}"}}"#).as_bytes(),
    );
    write(&qemu_dest.join("qemu-portable/bin/qemu-img"), b"x");
    write(
        &qemu_dest.join("qemu-portable/bin/qemu-system-aarch64"),
        b"x",
    );
    // wimlib: kept archive retained (hash-verified like qemu) + marker.
    let wim_dest = dir.join("wimlib-portable/wimlib-v1.14.5-62/macos-arm64");
    write(
        &wim_dest.join(".artifact/wimlib-portable-macos-arm64-1.14.5.tar.gz"),
        b"abc",
    );
    write(
        &wim_dest.join(".github-release-resolver.json"),
        format!(r#"{{"sha256":"{ABC_SHA256}"}}"#).as_bytes(),
    );
    write(&wim_dest.join("wimlib-portable/bin/wimlib-imagex"), b"x");
    // virtio: versioned file cache, content hashes to the lock pin.
    let virtio = dir.join("virtio-win/drivers-20261221/virtio-win.iso");
    write(&virtio, b"abc");

    let report = verify_locked(&lock, &root, HostTarget::MacosArm64, false).await;
    assert!(report.ok, "checks: {:?}", report.checks);
    assert!(report.checks.iter().all(|c| c.status == "ok"));

    // Delete an extracted binary (archive + marker intact): verify
    // must fail — a hash-only check would wrongly report ok.
    std::fs::remove_file(qemu_dest.join("qemu-portable/bin/qemu-img")).unwrap();
    let report = verify_locked(&lock, &root, HostTarget::MacosArm64, false).await;
    assert!(!report.ok);
    let q = report
        .checks
        .iter()
        .find(|c| c.component == "qemu")
        .unwrap();
    assert_eq!(q.status, "missing");
    write(&qemu_dest.join("qemu-portable/bin/qemu-img"), b"x");

    // Corrupt the virtio ISO: verify must fail closed on that check.
    write(&virtio, b"tampered");
    let report = verify_locked(&lock, &root, HostTarget::MacosArm64, false).await;
    assert!(!report.ok);
    let v = report
        .checks
        .iter()
        .find(|c| c.component == "virtio-win")
        .unwrap();
    assert_eq!(v.status, "checksum-mismatch");

    // TempDir drop removes the tree.
}

/// Regression: with `all_targets`, a PRESENT non-host cache entry that
/// fails verification (tampered archive) must fail the whole report —
/// only genuine absence (`not-cached`) is tolerated for non-host checks.
#[tokio::test(flavor = "multi_thread")]
async fn verify_all_targets_fails_on_tampered_non_host_cache() {
    let dir = tempdir();
    let dir = dir.path();
    let root = cache_root_at(dir);

    // Lock with every published target for qemu/wimlib (extra entries
    // beyond supported lists are ignored by verify).
    let mut lock = lock();
    for target in HostTarget::all() {
        if let Some(file) = patterned_file(Component::Qemu, target, "11.1.4") {
            lock.put(entry("qemu-v11.1.4-77", &file, ABC_SHA256));
        }
        if let Some(file) = patterned_file(Component::Wimlib, target, "1.14.5") {
            lock.put(entry("wimlib-v1.14.5-62", &file, ABC_SHA256));
        }
    }

    // Host (macos-arm64) entries verify ok…
    let qemu_dest = dest_dir(
        &root,
        Component::Qemu,
        "qemu-v11.1.4-77",
        HostTarget::MacosArm64,
    );
    write(
        &qemu_dest.join(".artifact/qemu-portable-macos-arm64-11.1.4.tar.gz"),
        b"abc",
    );
    write(
        &qemu_dest.join(".github-release-resolver.json"),
        format!(r#"{{"sha256":"{ABC_SHA256}"}}"#).as_bytes(),
    );
    write(&qemu_dest.join("qemu-portable/bin/qemu-img"), b"x");
    write(
        &qemu_dest.join("qemu-portable/bin/qemu-system-aarch64"),
        b"x",
    );
    let wim_dest = dest_dir(
        &root,
        Component::Wimlib,
        "wimlib-v1.14.5-62",
        HostTarget::MacosArm64,
    );
    write(
        &wim_dest.join(".artifact/wimlib-portable-macos-arm64-1.14.5.tar.gz"),
        b"abc",
    );
    write(
        &wim_dest.join(".github-release-resolver.json"),
        format!(r#"{{"sha256":"{ABC_SHA256}"}}"#).as_bytes(),
    );
    write(&wim_dest.join("wimlib-portable/bin/wimlib-imagex"), b"x");
    // …and a non-host (windows) qemu cache is present and intact.
    let win = HostTarget::WindowsX86_64;
    let win_dest = dest_dir(&root, Component::Qemu, "qemu-v11.1.4-77", win);
    let win_file = patterned_file(Component::Qemu, win, "11.1.4").unwrap();
    write(&win_dest.join(".artifact").join(&win_file), b"abc");
    write(
        &win_dest.join(".github-release-resolver.json"),
        format!(r#"{{"sha256":"{ABC_SHA256}"}}"#).as_bytes(),
    );
    write(
        &win_dest
            .join("qemu-portable/bin")
            .join(win.qemu_system_name()),
        b"x",
    );
    write(
        &win_dest.join("qemu-portable/bin").join(win.qemu_img_name()),
        b"x",
    );
    // virtio host file present + intact; other non-host entries absent.
    write(
        &dir.join("virtio-win/drivers-20261221/virtio-win.iso"),
        b"abc",
    );

    let report = verify_locked(&lock, &root, HostTarget::MacosArm64, true).await;
    assert!(report.ok, "checks: {:?}", report.checks);

    // Tamper the NON-HOST archive: report must now fail even though the
    // windows check is not `required`.
    write(&win_dest.join(".artifact").join(&win_file), b"tampered");
    let report = verify_locked(&lock, &root, HostTarget::MacosArm64, true).await;
    assert!(!report.ok, "tampered non-host cache must fail verify");
    let w = report
        .checks
        .iter()
        .find(|c| c.component == "qemu" && c.target == win.as_str())
        .unwrap();
    assert_eq!(w.status, "checksum-mismatch");
    assert!(!w.required);
}

#[test]
fn paths_find_cached_tags_without_lock_and_ignore_stray_iso() {
    let dir = tempdir();
    let dir = dir.path();
    let root = cache_root_at(dir);
    // A stray iso at the cache root is NOT a recognized location:
    // only versioned virtio-win/<tag>/virtio-win.iso counts.
    write(&dir.join("iso/virtio-win.iso"), b"x");
    // Qemu tree at some cached tag (no lock passed): found by scan of
    // <group>/<tag>/<target>/.
    write(
        &dir.join("qemu-portable/qemu-v11.1.3/macos-arm64/qemu-portable/bin/qemu-system-aarch64"),
        b"x",
    );
    write(
        &dir.join("qemu-portable/qemu-v11.1.3/macos-arm64/qemu-portable/bin/qemu-img"),
        b"x",
    );
    let located = locate_paths(&root, HostTarget::MacosArm64, None);
    assert!(
        located.virtio_iso.is_none(),
        "stray root iso must be ignored"
    );
    assert!(located.qemu_system.is_some());
    assert!(located.qemu_img.is_some());
    // TempDir drop removes the tree.
}

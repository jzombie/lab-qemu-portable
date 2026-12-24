//! Library-level profile tests against fabricated caches (zero network):
//! sentinel/archive verification, virtio file hashing, legacy
//! windows-headless cache recognition.

use lab_qemu_resolver::{
    cache_root_at, locate_paths, verify_locked, ComponentLock, HostTarget, LockedArtifact, Lockfile,
};
use std::collections::BTreeMap;
use std::path::Path;

// sha256("abc")
const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn locked(file: &str, sha: &str) -> LockedArtifact {
    LockedArtifact {
        file: file.into(),
        url: format!("https://example.invalid/{file}"),
        size: 3,
        sha256: sha.into(),
    }
}

fn lock() -> Lockfile {
    let mut qemu_targets = BTreeMap::new();
    qemu_targets.insert(
        "macos-arm64".into(),
        locked("qemu-portable-macos-arm64-11.1.4.tar.gz", ABC_SHA256),
    );
    let mut wimlib_targets = BTreeMap::new();
    wimlib_targets.insert(
        "macos-arm64".into(),
        locked("wimlib-portable-macos-arm64-1.14.5.tar.gz", ABC_SHA256),
    );
    let mut virtio_targets = BTreeMap::new();
    virtio_targets.insert("any".into(), locked("virtio-win.iso", ABC_SHA256));
    Lockfile {
        version: 1,
        repo: "jzombie/lab-qemu-portable".into(),
        components: BTreeMap::from([
            (
                "qemu".into(),
                ComponentLock {
                    tag: "qemu-v11.1.4-77".into(),
                    targets: qemu_targets,
                },
            ),
            (
                "wimlib".into(),
                ComponentLock {
                    tag: "wimlib-v1.14.5-62".into(),
                    targets: wimlib_targets,
                },
            ),
            (
                "virtio-win".into(),
                ComponentLock {
                    tag: "drivers-20261221".into(),
                    targets: virtio_targets,
                },
            ),
        ]),
        github: BTreeMap::new(),
    }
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

    // qemu: kept archive (hash-verified) + sentinel.
    let qemu_dest = dir.join("qemu-portable/qemu-v11.1.4-77");
    write(
        &qemu_dest.join(".artifact/qemu-portable-macos-arm64-11.1.4.tar.gz"),
        b"abc",
    );
    write(&qemu_dest.join("qemu-portable/bin/qemu-img"), b"x");
    write(
        &qemu_dest.join("qemu-portable/bin/qemu-system-aarch64"),
        b"x",
    );
    // wimlib: legacy sentinel-only tree (archive not retained).
    let wim_dest = dir.join("wimlib-portable/wimlib-v1.14.5-62");
    write(&wim_dest.join("wimlib-portable/bin/wimlib-imagex"), b"x");
    // virtio: versioned file cache, content hashes to the lock pin.
    let virtio = dir.join("virtio-win/drivers-20261221/virtio-win.iso");
    write(&virtio, b"abc");

    let report = verify_locked(&lock, &root, HostTarget::MacosArm64, false).await;
    assert!(report.ok, "checks: {:?}", report.checks);
    assert!(report.checks.iter().all(|c| c.status == "ok"));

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

#[test]
fn paths_recognize_legacy_windows_headless_layouts() {
    let dir = tempdir();
    let dir = dir.path();
    let root = cache_root_at(dir);
    // Legacy virtio location: <root>/iso/virtio-win.iso (windows-headless
    // iso cache group), no versioned dir.
    write(&dir.join("iso/virtio-win.iso"), b"x");
    // Legacy qemu tree at the pinned 11.1.3 tag (no lock passed).
    write(
        &dir.join("qemu-portable/qemu-v11.1.3/qemu-portable/bin/qemu-system-aarch64"),
        b"x",
    );
    write(
        &dir.join("qemu-portable/qemu-v11.1.3/qemu-portable/bin/qemu-img"),
        b"x",
    );
    let located = locate_paths(&root, HostTarget::MacosArm64, None);
    assert!(located
        .virtio_iso
        .unwrap()
        .ends_with(Path::new("iso").join("virtio-win.iso")));
    assert!(located.qemu_system.is_some());
    assert!(located.qemu_img.is_some());
    // TempDir drop removes the tree.
}

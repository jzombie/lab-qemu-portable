#![no_main]

use github_release_resolver::checksum::is_valid_sha256;
use github_release_resolver::validate_single_component;
use lab_qemu_resolver::Lockfile;
use libfuzzer_sys::fuzz_target;

// Arbitrary bytes as lab-qemu.lock.json. load must never panic; any
// accepted lockfile must satisfy the full validation contract (tag
// segments and asset files are single normal components, every digest
// is 64-hex, every URL is http(s), github keys match repo/tag/asset)
// and must round-trip save -> load identically.
fuzz_target!(|data: &[u8]| {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lab-qemu.lock.json");
    std::fs::write(&path, data).unwrap();
    let Ok(lock) = Lockfile::load(&path) else {
        return;
    };
    for comp in lock.components.values() {
        assert!(!comp.tag.is_empty());
        for seg in comp.tag.split('/') {
            assert!(
                validate_single_component(seg, "tag segment").is_ok(),
                "accepted lockfile with bad tag segment {seg:?} in {:?}",
                comp.tag
            );
        }
        for art in comp.targets.values() {
            assert!(
                validate_single_component(&art.file, "file").is_ok(),
                "accepted lockfile with bad file {:?}",
                art.file
            );
            assert!(
                is_valid_sha256(&art.sha256),
                "accepted lockfile with bad sha256 {:?}",
                art.sha256
            );
            assert!(
                art.url.starts_with("https://") || art.url.starts_with("http://"),
                "accepted lockfile with non-http(s) url {:?}",
                art.url
            );
        }
    }
    for (key, e) in &lock.github {
        assert_eq!(
            key,
            &Lockfile::github_key(&e.repo, &e.tag, &e.asset),
            "accepted lockfile with mismatched github key {key:?}"
        );
        for seg in e.tag.split('/') {
            assert!(validate_single_component(seg, "github tag segment").is_ok());
        }
        assert!(validate_single_component(&e.asset, "github asset").is_ok());
        assert!(is_valid_sha256(&e.sha256), "bad github sha256 {:?}", e.sha256);
        assert!(
            e.url.starts_with("https://") || e.url.starts_with("http://"),
            "bad github url {:?}",
            e.url
        );
    }
    let path2 = dir.path().join("roundtrip.json");
    lock.save(&path2).unwrap();
    assert_eq!(Lockfile::load(&path2).unwrap(), lock);
});

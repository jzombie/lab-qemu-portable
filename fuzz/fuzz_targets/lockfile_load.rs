#![no_main]

use github_release_resolver::checksum::is_valid_sha256;
use github_release_resolver::validate_single_component;
use github_release_resolver::Lockfile;
use libfuzzer_sys::fuzz_target;

// Arbitrary bytes as a lockfile. load must never panic; any accepted
// lockfile must satisfy the full validation contract (tag segments
// and asset files are single normal components, every digest is
// 64-hex, every URL is http(s), entry keys match repo/tag/asset) and
// must round-trip save -> load identically.
fuzz_target!(|data: &[u8]| {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock.json");
    std::fs::write(&path, data).unwrap();
    let Ok(lock) = Lockfile::load(&path) else {
        return;
    };
    assert_eq!(lock.version, 1);
    for (key, e) in &lock.entries {
        assert_eq!(
            key,
            &Lockfile::entry_key(&e.repo, &e.tag, &e.asset),
            "accepted lockfile with mismatched entry key {key:?}"
        );
        assert!(!e.tag.is_empty());
        for seg in e.tag.split('/') {
            assert!(
                validate_single_component(seg, "tag segment").is_ok(),
                "accepted lockfile with bad tag segment {seg:?} in {:?}",
                e.tag
            );
        }
        assert!(
            validate_single_component(&e.asset, "asset").is_ok(),
            "accepted lockfile with bad asset {:?}",
            e.asset
        );
        assert!(
            is_valid_sha256(&e.sha256),
            "accepted lockfile with bad sha256 {:?}",
            e.sha256
        );
        assert!(
            e.url.starts_with("https://") || e.url.starts_with("http://"),
            "accepted lockfile with non-http(s) url {:?}",
            e.url
        );
    }
    let path2 = dir.path().join("roundtrip.json");
    lock.save(&path2).unwrap();
    assert_eq!(Lockfile::load(&path2).unwrap(), lock);
});

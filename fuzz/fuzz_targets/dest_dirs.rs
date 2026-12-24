#![no_main]

use arbitrary::Arbitrary;
use lab_qemu_resolver::{cache_root_at, dest_dir, gh_dest_dir, Component, HostTarget};
use libfuzzer_sys::fuzz_target;
use std::path::{Component as PathComponent, Path};

fn assert_single_component(p: &Path, what: &str) {
    let mut comps = p.components();
    let first = comps.next();
    assert!(comps.next().is_none(), "{what} must be ONE component: {p:?}");
    match first {
        Some(PathComponent::Normal(n)) => {
            assert!(n != "." && n != "..", "{what} is a dot component: {p:?}");
        }
        other => panic!("{what} is not a Normal component: {other:?} in {p:?}"),
    }
}

// dest_dir / gh_dest_dir with hostile tag/asset/owner strings (Repo
// built via pub fields, bypassing Repo::parse): results must always
// stay under the cache root with each varying part exactly one
// normal component, and distinct assets must not collide.
fuzz_target!(|data: &[u8]| {
    let mut u = arbitrary::Unstructured::new(data);
    let owner: String = u.arbitrary().unwrap_or_default();
    let name: String = u.arbitrary().unwrap_or_default();
    let tag: String = u.arbitrary().unwrap_or_default();
    let asset: String = u.arbitrary().unwrap_or_default();

    let root_path = Path::new("/tmp/lab-qemu-fuzz-cache");
    let root = cache_root_at(root_path.to_path_buf());

    for comp in Component::all() {
        let dest = dest_dir(&root, comp, &tag, HostTarget::LinuxX86_64);
        let rel = dest
            .strip_prefix(root_path)
            .unwrap_or_else(|_| panic!("dest {dest:?} escaped root (tag={tag:?})"));
        let parts: Vec<&Path> = rel.components().map(|c| c.as_os_str().as_ref()).collect();
        let _ = parts;
        let comps: Vec<std::ffi::OsString> =
            rel.components().map(|c| c.as_os_str().to_os_string()).collect();
        // group, tag, [target]
        let expected = if comp == Component::VirtioWin { 2 } else { 3 };
        assert_eq!(comps.len(), expected, "dest {dest:?} for component {comp:?} tag={tag:?}");
        assert_single_component(Path::new(&comps[1]), "tag component");
        for c in rel.components() {
            assert!(
                matches!(c, PathComponent::Normal(_)),
                "non-normal component in dest {dest:?}"
            );
        }
    }

    let repo = github_release_resolver::Repo { owner, name };
    let dest = gh_dest_dir(&root, &repo, &tag, &asset);
    let rel = dest
        .strip_prefix(root_path)
        .unwrap_or_else(|_| panic!("gh dest {dest:?} escaped root"));
    let comps: Vec<std::ffi::OsString> =
        rel.components().map(|c| c.as_os_str().to_os_string()).collect();
    assert_eq!(comps.len(), 5, "gh dest {dest:?} must be gh/owner/repo/tag/asset");
    assert_eq!(comps[0], "gh");
    for (i, what) in [(1, "owner"), (2, "repo"), (3, "tag"), (4, "asset")] {
        assert_single_component(Path::new(&comps[i]), what);
    }

    // Distinct assets (differing by a suffix) never share a dest.
    let other_asset = format!("{asset}x");
    let dest2 = gh_dest_dir(&root, &repo, &tag, &other_asset);
    assert_ne!(dest, dest2, "asset collision: {asset:?} vs {other_asset:?}");
});

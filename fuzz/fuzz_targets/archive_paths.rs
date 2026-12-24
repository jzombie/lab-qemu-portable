#![no_main]

use arbitrary::Arbitrary;
use github_release_resolver::extract::{resolve_link_target, safe_rel_path};
use libfuzzer_sys::fuzz_target;
use std::path::{Component, Path};

// Pure path validators on hostile strings.
// * safe_rel_path Ok  => relative, all-Normal components, non-empty;
// * resolve_link_target Ok => all-Normal resolved components
//   (lexically contained under its base by construction).
fuzz_target!(|data: &[u8]| {
    let mut u = arbitrary::Unstructured::new(data);
    let entry: String = u.arbitrary().unwrap_or_default();
    let base: String = u.arbitrary().unwrap_or_default();
    let target: String = u.arbitrary().unwrap_or_default();

    if let Ok(rel) = safe_rel_path(Path::new(&entry)) {
        assert!(!rel.as_os_str().is_empty(), "empty rel for {entry:?}");
        assert!(rel.is_relative(), "absolute rel for {entry:?}");
        for c in rel.components() {
            assert!(
                matches!(c, Component::Normal(_)),
                "non-normal component in {rel:?} from {entry:?}"
            );
        }
    }

    if let Ok(resolved) = resolve_link_target(Path::new(&base), &target) {
        for c in resolved.components() {
            assert!(
                matches!(c, Component::Normal(_)),
                "non-normal component in resolved {resolved:?} (base={base:?} target={target:?})"
            );
        }
    }
});

#![no_main]

use arbitrary::Arbitrary;
use github_release_resolver::{validate_single_component, Repo};
use libfuzzer_sys::fuzz_target;
use std::path::{Component, Path};

// Repo::parse and validate_single_component on hostile strings.
// validate_single_component Ok => genuine single normal component.
// Repo::parse Ok => GitHub-syntax invariants only (non-empty, not
// "."/"..", ASCII allowlist) + full_name round-trip. Reserved Windows
// stems / trailing dots ("CON/repo", "o/nul.git", "a./b") are LEGAL
// Repo output — gh_dest_dir percent-encodes via safe_component — so
// they must NOT be asserted against validate_single_component here.
fuzz_target!(|data: &[u8]| {
    let mut u = arbitrary::Unstructured::new(data);
    let s: String = u.arbitrary().unwrap_or_default();

    if validate_single_component(&s, "fuzz").is_ok() {
        let mut comps = Path::new(&s).components();
        assert!(
            matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none(),
            "validate_single_component accepted non-single-component {s:?}"
        );
        assert!(!s.contains('/'), "separator in accepted component {s:?}");
        assert!(!s.contains('\\'), "separator in accepted component {s:?}");
    }

    if let Ok(repo) = Repo::parse(&s) {
        for part in [&repo.owner, &repo.name] {
            assert!(!part.is_empty(), "empty repo part from {s:?}");
            assert!(
                part != "." && part != "..",
                "dot repo part {part:?} from {s:?}"
            );
            assert!(
                part.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
                "Repo::parse accepted bad chars in {part:?}"
            );
        }
        assert_eq!(Repo::parse(&repo.full_name()).unwrap(), repo);
    }
});

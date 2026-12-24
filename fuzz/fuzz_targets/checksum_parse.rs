#![no_main]

use arbitrary::Arbitrary;
use github_release_resolver::checksum::{is_valid_sha256, normalize_digest};
use github_release_resolver::{parse_sha256sums, parse_sidecar};
use libfuzzer_sys::fuzz_target;

// Checksum text parsers on hostile input. Any returned digest must be
// exactly 64 lowercase hex chars actually present (case-insensitively)
// in the input text.
fuzz_target!(|data: &[u8]| {
    let mut u = arbitrary::Unstructured::new(data);
    let text: String = u.arbitrary().unwrap_or_default();
    let filename: String = u.arbitrary().unwrap_or_default();

    if let Some(h) = normalize_digest(&text) {
        assert!(is_valid_sha256(&h) && h == h.to_ascii_lowercase(), "normalize_digest: {h:?}");
        assert!(
            text.to_ascii_lowercase().contains(&h),
            "normalized digest {h:?} not present in {text:?}"
        );
    }

    if let Some(h) = parse_sidecar(&text) {
        assert!(is_valid_sha256(&h) && h == h.to_ascii_lowercase(), "parse_sidecar: {h:?}");
        assert!(
            text.split_whitespace().any(|t| t.eq_ignore_ascii_case(&h)),
            "sidecar digest {h:?} not a token of {text:?}"
        );
    }

    if let Some(h) = parse_sha256sums(&text, &filename) {
        assert!(is_valid_sha256(&h) && h == h.to_ascii_lowercase(), "parse_sha256sums: {h:?}");
        assert!(
            text.split_whitespace().any(|t| t.eq_ignore_ascii_case(&h)),
            "sums digest {h:?} not a token of {text:?}"
        );
    }
});

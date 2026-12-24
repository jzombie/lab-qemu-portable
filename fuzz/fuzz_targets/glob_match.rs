#![no_main]

use arbitrary::Arbitrary;
use github_release_resolver::glob_match;
use libfuzzer_sys::fuzz_target;

/// Independent DP oracle for `*`/`?` wildcard matching.
fn oracle(pattern: &[char], text: &[char]) -> bool {
    let (p, t) = (pattern.len(), text.len());
    let mut dp = vec![vec![false; t + 1]; p + 1];
    dp[0][0] = true;
    for i in 1..=p {
        if pattern[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p {
        for j in 1..=t {
            dp[i][j] = match pattern[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                c => c == text[j - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[p][t]
}

// glob_match must agree with the DP oracle on every input (and must
// not blow up: inputs are capped so the oracle stays cheap).
fuzz_target!(|data: &[u8]| {
    let mut u = arbitrary::Unstructured::new(data);
    let pattern: String = u.arbitrary().unwrap_or_default();
    let text: String = u.arbitrary().unwrap_or_default();
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    if p.len() > 128 || t.len() > 128 {
        return;
    }
    assert_eq!(
        glob_match(&pattern, &text),
        oracle(&p, &t),
        "pattern={pattern:?} text={text:?}"
    );
    // Wildcard-free patterns are plain equality.
    if !pattern.contains('*') && !pattern.contains('?') {
        assert_eq!(glob_match(&pattern, &text), pattern == text);
    }
});

//! Release/asset model and the pure (zero-network) resolution logic.
//!
//! Resolution operates on an already-fetched list of [`Release`]s so it can
//! be unit-tested against fixture indexes with no network access. The live
//! HTTP client ([`crate::GithubClient`]) is a thin wrapper that fetches the
//! list and delegates here.

use crate::checksum::normalize_digest;
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

/// An `owner/repo` pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Repo {
    pub owner: String,
    pub name: String,
}

impl Repo {
    pub fn parse(s: &str) -> Result<Self> {
        let mut parts = s.split('/');
        let (Some(owner), Some(name)) = (parts.next(), parts.next()) else {
            return Err(Error::resolution(format!("expected owner/repo, got {s:?}")));
        };
        if parts.next().is_some() || owner.is_empty() || name.is_empty() {
            return Err(Error::resolution(format!("expected owner/repo, got {s:?}")));
        }
        let valid = |p: &str| {
            p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if !valid(owner)
            || !valid(name)
            || owner == "."
            || owner == ".."
            || name == "."
            || name == ".."
        {
            return Err(Error::resolution(format!(
                "invalid owner/repo characters in {s:?}"
            )));
        }
        Ok(Repo {
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

impl std::fmt::Display for Repo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Windows reserved DOS device names, matched on the stem before the
/// first `.` (so `NUL.tar.gz` is reserved too), case-insensitively:
/// `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`. Creating
/// such a component on Windows fails or aliases the device, so cache
/// path builders must reject or percent-encode them.
pub fn is_windows_reserved_component(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or(s);
    let up = stem.to_ascii_uppercase();
    if matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let b = up.as_bytes();
    b.len() == 4
        && (b.starts_with(b"COM") || b.starts_with(b"LPT"))
        && (b'1'..=b'9').contains(&b[3])
}

/// Validate that `s` is usable as ONE normal path component (a bare
/// file/dir name): non-empty, not `.`/`..`, no separators, drive or UNC
/// prefixes, reserved `:` (Windows drive/ADS), or NUL. Asset names and
/// lockfile `file` fields flow into `join()` calls before checksum
/// verification, so `../../x` or an absolute path must fail here rather
/// than escape the staging/cache directory. Trailing `.`/` ` and
/// Windows reserved device stems are also rejected: Windows silently
/// strips trailing dots/spaces and refuses or aliases reserved names.
pub fn validate_single_component(s: &str, what: &str) -> Result<()> {
    let invalid = |why: &str| {
        Err(Error::resolution(format!(
            "invalid {what} {s:?}: {why} (must be a single normal path component)"
        )))
    };
    if s.is_empty() {
        return invalid("empty");
    }
    if s == "." || s == ".." {
        return invalid("dot component");
    }
    if s.ends_with('.') || s.ends_with(' ') {
        return invalid("trailing '.' or space (stripped on Windows)");
    }
    if is_windows_reserved_component(s) {
        return invalid("Windows reserved device name");
    }
    if s.contains('\0') || s.contains('/') || s.contains('\\') {
        return invalid("contains a path separator or NUL");
    }
    if s.contains(':') {
        return invalid("contains ':' (drive/ADS prefix or reserved on Windows)");
    }
    let mut comps = Path::new(s).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(os)), None) if os == s => Ok(()),
        _ => invalid("not a single normal component"),
    }
}

/// One asset of a GitHub release, as returned by the REST API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    #[serde(default)]
    pub size: u64,
    pub browser_download_url: String,
    /// API-provided digest (`sha256:<hex>`), when GitHub supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

impl ReleaseAsset {
    /// Normalized SHA-256 from the API digest field, if present and valid.
    pub fn api_sha256(&self) -> Option<String> {
        self.digest.as_deref().and_then(normalize_digest)
    }
}

/// One GitHub release, as returned by the REST API list/get endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl Release {
    fn sort_key(&self) -> (&str, &str) {
        (
            self.published_at.as_deref().unwrap_or(""),
            self.created_at.as_deref().unwrap_or(""),
        )
    }
}

/// Which release to pick from a list. `latest`/`prefix` resolution always
/// filters by listing releases — never the `/releases/latest` shortcut,
/// which is wrong for multi-stream repositories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ref {
    /// Exact tag name.
    Exact(String),
    /// Newest non-draft, non-prerelease release.
    Latest,
    /// Newest non-draft, non-prerelease release whose tag equals `prefix`
    /// or extends it. When the prefix ends in a digit (a complete version
    /// component) the continuation must start with `-` or `.`, so series
    /// `qemu-v11.1.4` matches rebuild `qemu-v11.1.4-77` but not
    /// `qemu-v11.1.40`; open stream prefixes such as `qemu-v` match any
    /// continuation.
    LatestByPrefix(String),
}

impl Ref {
    /// Parse the simple CLI forms: `latest` or an explicit tag/prefix.
    /// Callers that need to distinguish exact-vs-series for a bare string
    /// should construct the variant directly.
    pub fn parse(s: &str) -> Self {
        if s == "latest" {
            Ref::Latest
        } else {
            Ref::Exact(s.to_string())
        }
    }
}

/// How to select an asset within the chosen release. Matching must yield
/// exactly one asset; zero or multiple matches fail closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetSelector {
    Exact(String),
    /// `*` (any run) and `?` (single char) wildcards, e.g.
    /// `qemu-portable-linux-x86_64-*.tar.xz`.
    Glob(String),
}

impl AssetSelector {
    pub fn pattern(&self) -> &str {
        match self {
            AssetSelector::Exact(n) => n,
            AssetSelector::Glob(p) => p,
        }
    }
    pub fn matches(&self, asset_name: &str) -> bool {
        match self {
            AssetSelector::Exact(n) => n == asset_name,
            AssetSelector::Glob(p) => glob_match(p, asset_name),
        }
    }
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    // Classic iterative wildcard match with backtracking on '*'.
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut retry) = (usize::MAX, 0usize);
    while ti < t.len() {
        // '*' must be tried as a wildcard BEFORE literal equality:
        // otherwise pattern "*" against text "*…" wrongly consumes
        // the star as a literal and backtracking is lost (fuzz-found).
        if pi < p.len() && p[pi] == '*' {
            star = pi;
            retry = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            retry += 1;
            ti = retry;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Where a resolved artifact's SHA-256 came from, in trust order:
/// lock entry > API digest > checksum sidecar / SHA256SUMS > computed
/// on first fetch (trust-on-first-use, lock/update step only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChecksumSource {
    Lock,
    ApiDigest,
    Sidecar,
    Sha256Sums,
    Computed,
}

impl ChecksumSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChecksumSource::Lock => "lock",
            ChecksumSource::ApiDigest => "api-digest",
            ChecksumSource::Sidecar => "sidecar",
            ChecksumSource::Sha256Sums => "sha256sums",
            ChecksumSource::Computed => "computed",
        }
    }
}

/// The typed resolution result: one concrete asset in one concrete release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Artifact {
    /// `owner/repo`
    pub repo: String,
    pub tag: String,
    /// Asset file name.
    pub asset: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum_source: Option<ChecksumSource>,
}

fn prefix_matches(tag: &str, prefix: &str) -> bool {
    // A prefix ending in a digit looks like a complete version/date
    // component, so require a separator boundary before any continuation
    // (`qemu-v11.1.4` must not match `qemu-v11.1.40`). A prefix ending in
    // a letter or `-` is an open stream prefix (`qemu-v`, `drivers-`).
    match tag.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => {
            if prefix.ends_with(|c: char| c.is_ascii_digit()) {
                rest.starts_with('-') || rest.starts_with('.')
            } else {
                true
            }
        }
        None => false,
    }
}

/// Pick the release for `rref` from a fetched list (pure, no network).
/// Drafts are excluded everywhere; prereleases only for exact pins.
pub fn select_release<'a>(releases: &'a [Release], rref: &Ref) -> Result<&'a Release> {
    match rref {
        Ref::Exact(tag) => releases
            .iter()
            .find(|r| !r.draft && &r.tag_name == tag)
            .ok_or_else(|| Error::resolution(format!("no release with tag {tag:?}"))),
        Ref::Latest => newest(
            releases.iter().filter(|r| !r.draft && !r.prerelease),
            "no (non-prerelease) releases found",
        ),
        Ref::LatestByPrefix(prefix) => newest(
            releases
                .iter()
                .filter(|r| !r.draft && !r.prerelease && prefix_matches(&r.tag_name, prefix)),
            &format!("no release with tag prefix {prefix:?}"),
        ),
    }
}

fn newest<'a>(
    candidates: impl Iterator<Item = &'a Release>,
    none_msg: &str,
) -> Result<&'a Release> {
    // ISO-8601 UTC timestamps sort lexicographically; fall back to tag.
    candidates
        .max_by(|a, b| {
            a.sort_key()
                .cmp(&b.sort_key())
                .then_with(|| a.tag_name.cmp(&b.tag_name))
        })
        .ok_or_else(|| Error::resolution(none_msg.to_string()))
}

/// Select exactly one asset from a release (pure, fail-closed on ambiguity).
pub fn select_asset<'a>(
    release: &'a Release,
    selector: &AssetSelector,
) -> Result<&'a ReleaseAsset> {
    let matches: Vec<&ReleaseAsset> = release
        .assets
        .iter()
        .filter(|a| selector.matches(&a.name))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(Error::resolution(format!(
            "release {} has no asset matching {:?} (assets: {})",
            release.tag_name,
            selector.pattern(),
            release
                .assets
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        _ => Err(Error::resolution(format!(
            "asset selector {:?} matches {} assets in release {} ({}); refusing ambiguous resolution",
            selector.pattern(),
            matches.len(),
            release.tag_name,
            matches.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

/// Full pure resolution: release list + ref + selector -> typed artifact.
/// The SHA-256 comes from the asset's API digest when present; callers
/// layer lock/sidecar checksums on top (see `crate::GithubClient`).
pub fn resolve_from_releases(
    releases: &[Release],
    repo: &Repo,
    rref: &Ref,
    selector: &AssetSelector,
) -> Result<Artifact> {
    let release = select_release(releases, rref)?;
    artifact_from(repo, release, select_asset(release, selector)?)
}

pub fn artifact_from(repo: &Repo, release: &Release, asset: &ReleaseAsset) -> Result<Artifact> {
    // The asset name becomes a path under the staging dir before any
    // checksum check; a hostile release payload must not be able to
    // aim the download outside it. (Tags are NOT single-component
    // validated here: third-party tags legitimately contain '/', and
    // filesystem use of tags is the caller's dest-dir construction.)
    validate_single_component(&asset.name, "asset name")?;
    let sha256 = asset.api_sha256();
    Ok(Artifact {
        repo: repo.full_name(),
        tag: release.tag_name.clone(),
        asset: asset.name.clone(),
        url: asset.browser_download_url.clone(),
        size: asset.size,
        checksum_source: if sha256.is_some() {
            Some(ChecksumSource::ApiDigest)
        } else {
            None
        },
        sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> ReleaseAsset {
        ReleaseAsset {
            name: name.to_string(),
            size: 10,
            browser_download_url: format!("https://example.invalid/dl/{name}"),
            digest: Some(format!("sha256:{}", "a".repeat(64))),
        }
    }
    fn rel(tag: &str, published: &str) -> Release {
        Release {
            tag_name: tag.to_string(),
            name: None,
            draft: false,
            prerelease: false,
            published_at: Some(published.to_string()),
            created_at: None,
            assets: vec![asset("qemu-portable-linux-x86_64-11.1.4.tar.xz")],
        }
    }
    fn fixture() -> Vec<Release> {
        vec![
            rel("qemu-v11.1.4", "2026-12-07T00:00:00Z"),
            rel("qemu-v11.1.4-77", "2026-12-09T00:00:00Z"),
            rel("qemu-v11.1.40", "2026-12-20T00:00:00Z"),
            rel("wimlib-v1.14.5-62", "2026-12-09T00:00:00Z"),
            rel("drivers-20261221", "2026-12-21T00:00:00Z"),
            Release {
                prerelease: true,
                ..rel("qemu-v11.2.0-rc1", "2026-12-25T00:00:00Z")
            },
        ]
    }

    #[test]
    fn exact_latest_and_prefix() {
        let repo = Repo::parse("jzombie/lab-qemu-portable").unwrap();
        let sel = AssetSelector::Exact("qemu-portable-linux-x86_64-11.1.4.tar.xz".into());
        let f = fixture();
        // Exact
        let a = resolve_from_releases(&f, &repo, &Ref::Exact("qemu-v11.1.4".into()), &sel).unwrap();
        assert_eq!(a.tag, "qemu-v11.1.4");
        // Latest overall excludes prerelease rc1, picks newest published.
        let a = resolve_from_releases(&f, &repo, &Ref::Latest, &sel).unwrap();
        assert_eq!(a.tag, "drivers-20261221");
        // Series: newest rebuild of 11.1.4, NOT 11.1.40, NOT the rc.
        let a = resolve_from_releases(&f, &repo, &Ref::LatestByPrefix("qemu-v11.1.4".into()), &sel)
            .unwrap();
        assert_eq!(a.tag, "qemu-v11.1.4-77");
        // Stream prefix.
        let a =
            resolve_from_releases(&f, &repo, &Ref::LatestByPrefix("qemu-v".into()), &sel).unwrap();
        assert_eq!(a.tag, "qemu-v11.1.40");
        // Missing exact fails.
        assert!(resolve_from_releases(&f, &repo, &Ref::Exact("nope".into()), &sel).is_err());
    }

    #[test]
    fn selector_exactly_one() {
        let repo = Repo::parse("o/r").unwrap();
        let mut r = rel("t1", "2026-01-01T00:00:00Z");
        r.assets = vec![asset("a-linux-x.tar.xz"), asset("a-macos.tar.gz")];
        let ok = resolve_from_releases(
            std::slice::from_ref(&r),
            &repo,
            &Ref::Exact("t1".into()),
            &AssetSelector::Glob("a-linux-*".into()),
        );
        assert!(ok.is_ok());
        // Ambiguous glob fails closed.
        let amb = resolve_from_releases(
            std::slice::from_ref(&r),
            &repo,
            &Ref::Exact("t1".into()),
            &AssetSelector::Glob("a-*".into()),
        )
        .unwrap_err();
        assert_eq!(amb.kind(), crate::ErrorKind::Resolution);
        // Missing fails.
        assert!(resolve_from_releases(
            std::slice::from_ref(&r),
            &repo,
            &Ref::Exact("t1".into()),
            &AssetSelector::Exact("nope".into()),
        )
        .is_err());
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("a-*.tar.xz", "a-linux-1.tar.xz"));
        assert!(!glob_match("a-*.tar.xz", "a-linux-1.tar.gz"));
        assert!(glob_match("a-?.zip", "a-1.zip"));
        assert!(!glob_match("a-?.zip", "a-12.zip"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*x*z", "abxyz"));
        assert!(!glob_match("a*x*z", "abxy"));
        // Fuzz regression: a pattern '*' is a wildcard even when the
        // text character at the same position is also '*'.
        assert!(glob_match("*", "*6"));
        assert!(glob_match("*.txt", "*.txt"));
        assert!(glob_match("a*c", "a*c"));
        assert!(glob_match("*", ""));
        assert!(glob_match("**", "anything"));
    }

    #[test]
    fn repo_parse() {
        assert!(Repo::parse("owner/repo").is_ok());
        assert!(Repo::parse("owner").is_err());
        assert!(Repo::parse("a/b/c").is_err());
        assert!(Repo::parse("../evil").is_err());
        assert!(Repo::parse("own er/repo").is_err());
    }
}

//! Live GitHub REST client (async, via reqwest + reqwest-drive).
//!
//! The mechanism mirrors windows-headless's downloader, generalized:
//!
//! * Releases are listed (`GET /repos/{owner}/{repo}/releases`) and filtered
//!   locally by [`crate::Ref`] — never `/releases/latest`, which is wrong for
//!   multi-stream repos.
//! * Optional bearer token (`--token` / `$GITHUB_TOKEN` / `$GH_TOKEN`):
//!   unauthenticated calls share the 60 req/hr per-IP bucket.
//! * Small responses (release lists, checksum sidecars) go through the
//!   reqwest-drive middleware stack — SIMD single-file cache respecting
//!   response headers, plus throttling/backoff retries. Caches are
//!   process-scoped under the discovered `.cache` for now; a persistent
//!   cache file under the caller's cache-manager root is pending
//!   `simd-r-drive` native locking (see [`GithubClient::with_cache_file`]).
//! * Large asset downloads are streaming GETs with `CacheBypass` (the
//!   middleware cache never buffers multi-hundred-MB bodies), hashed
//!   on the fly — no HEAD probes against release asset URLs.
//!
//! Note: reqwest-drive's store is thread-safe within a process but not
//! multi-process safe for concurrent writers to the same file: the
//! `simd-r-drive` handle keeps an in-memory index, tail offset, and
//! mmap for its whole lifetime, so a per-request lock cannot help —
//! any lock must wrap the entire handle lifetime. That invariant
//! belongs to `simd-r-drive` itself (`DataStore::open` owning an
//! exclusive lock, returning a typed busy error), with `reqwest-drive`
//! owning the contention/fallback policy; `cache-manager` stays out
//! of it (layout only). Until that native locking lands, the
//! persistent-file constructor below is stubbed with `todo!()` and
//! must not run — this crate deliberately carries no workaround
//! sidecar lock of its own. (The advisory lock in
//! [`crate::ensure_cached`] is a separate pattern: it serializes
//! artifact installs, not the drive store.)
//!
//! Timeouts: connect and per-read timeouts (30s) bound stalled sockets
//! without a total deadline that would abort large downloads; the
//! throttle middleware retries 429/5xx with backoff on top.

use crate::checksum::{parse_sha256sums, parse_sidecar};
use crate::error::{Error, Result};
use crate::model::{
    artifact_from, resolve_from_releases, select_asset, Artifact, AssetSelector, ChecksumSource,
    Ref, Release, Repo,
};
use reqwest_drive::{CacheBypass, CachePolicy, DriveCache, DriveThrottleBackoff, ThrottlePolicy};
use reqwest_middleware::ClientWithMiddleware;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const DEFAULT_BASE_URL: &str = "https://api.github.com";
pub const USER_AGENT: &str = "github-release-resolver/0.1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedFile {
    pub sha256: String,
    pub size: u64,
}

fn cache_policy() -> CachePolicy {
    CachePolicy {
        // Release lists/sidecars change rarely; GitHub also sends its own
        // cache headers, which `respect_headers` honors.
        default_ttl: Duration::from_secs(3600),
        respect_headers: true,
        cache_status_override: None,
    }
}

fn throttle_policy() -> ThrottlePolicy {
    ThrottlePolicy {
        base_delay_ms: 200,
        adaptive_jitter_ms: 100,
        max_concurrent: 2,
        max_retries: 3,
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Build the middleware client over a reqwest client with explicit
/// timeouts (reqwest-drive's `init_client_with_cache_and_throttle` uses
/// `Client::new()` — no timeouts at all, so a stalled socket hangs
/// forever). Middleware order matches reqwest-drive's helper.
fn http_client(
    cache: Arc<DriveCache>,
    throttle: Arc<DriveThrottleBackoff>,
) -> Result<ClientWithMiddleware> {
    let inner = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(|e| Error::io(format!("building HTTP client: {e}")))?;
    Ok(reqwest_middleware::ClientBuilder::new(inner)
        .with_arc(cache)
        .with_arc(throttle)
        .build())
}

pub struct GithubClient {
    base_url: String,
    token: Option<String>,
    http: ClientWithMiddleware,
}

impl GithubClient {
    /// Client with a process-scoped reqwest-drive cache (auto-placed via
    /// cache-manager discovery, cleaned up on process shutdown).
    pub fn new(token: Option<String>) -> Result<Self> {
        Self::with_base_url(token, DEFAULT_BASE_URL)
    }

    pub fn with_base_url(token: Option<String>, base_url: &str) -> Result<Self> {
        let (cache, throttle) = reqwest_drive::init_cache_process_scoped_with_throttle(
            cache_policy(),
            throttle_policy(),
        )
        .map_err(|e| Error::io(format!("initializing reqwest-drive cache: {e}")))?;
        Ok(GithubClient {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            http: http_client(cache, throttle)?,
        })
    }

    /// Client with a persistent reqwest-drive cache file (typically
    /// `<cache-root>/reqwest-drive/cache_storage.bin` via cache-manager,
    /// so API responses survive across CLI invocations).
    ///
    /// TODO: blocked on `simd-r-drive` owning the lock natively —
    /// `DataStore::open` must acquire an exclusive lock (sidecar file,
    /// held for the store's whole lifetime) and return a typed busy
    /// error, with `reqwest-drive` applying the fallback policy
    /// (process-scoped store) on contention. Until that lands this
    /// constructor must not run: opening a persistent store here
    /// without the native lock risks multi-process corruption, and
    /// this crate carries no workaround lock of its own.
    pub fn with_cache_file(
        token: Option<String>,
        base_url: &str,
        cache_file: &Path,
    ) -> Result<Self> {
        let _ = (token, base_url, cache_file);
        todo!(
            "persistent reqwest-drive cache pending simd-r-drive native locking \
             (DataStore::open owns the exclusive lock; reqwest-drive owns the \
             process-scoped fallback policy)"
        )
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn api_request(&self, url: &str) -> reqwest_middleware::RequestBuilder {
        let mut req = self
            .http
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", USER_AGENT);
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        req
    }

    /// List all releases of `repo` (paginated). Small responses ride the
    /// reqwest-drive cache.
    pub async fn list_releases(&self, repo: &Repo) -> Result<Vec<Release>> {
        let mut out = Vec::new();
        let mut page = 1u32;
        loop {
            let url = format!(
                "{}/repos/{}/{}/releases?per_page=100&page={page}",
                self.base_url, repo.owner, repo.name
            );
            let resp = self
                .api_request(&url)
                .send()
                .await
                .map_err(|e| Error::download(format!("GET {url}: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(api_status_error(&url, status));
            }
            let text = resp
                .text()
                .await
                .map_err(|e| Error::download(format!("reading {url}: {e}")))?;
            let mut batch: Vec<Release> = serde_json::from_str(&text).map_err(|e| {
                Error::resolution(format!("parsing releases response for {repo}: {e}"))
            })?;
            let n = batch.len();
            out.append(&mut batch);
            if n < 100 {
                break;
            }
            page += 1;
        }
        Ok(out)
    }

    /// Download a small text resource (checksum sidecars, SHA256SUMS)
    /// through the cached client.
    pub async fn download_text(&self, url: &str) -> Result<String> {
        let resp = self
            .http
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| Error::download(format!("GET {url}: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(Error::download(format!("GET {url}: HTTP {status}")));
        }
        resp.text()
            .await
            .map_err(|e| Error::download(format!("reading {url}: {e}")))
    }

    /// Stream-download `url` to `dest` (CacheBypass: never buffered by the
    /// response cache), hashing on the fly and invoking
    /// `progress(bytes_done, bytes_total_or_0)` per chunk. No HEAD probe.
    pub async fn download_to(
        &self,
        url: &str,
        dest: &Path,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<DownloadedFile> {
        let mut req = self.http.get(url).header("User-Agent", USER_AGENT);
        // Only send credentials to the API host itself, never to the
        // redirect target (S3 etc.).
        if let Some(token) = &self.token {
            if url.starts_with(&self.base_url) {
                req = req.bearer_auth(token);
            }
        }
        req.extensions().insert(CacheBypass(true));
        let mut resp = req
            .send()
            .await
            .map_err(|e| Error::download(format!("GET {url}: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(Error::download(format!("GET {url}: HTTP {status}")));
        }
        let total = resp.content_length().unwrap_or(0);
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| Error::io(format!("creating {}: {e}", parent.display())))?;
            }
        }
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|e| Error::io(format!("creating {}: {e}", dest.display())))?;
        let mut hasher = Sha256::new();
        let mut done: u64 = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Error::download(format!("downloading {url}: {e}")))?
        {
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| Error::io(format!("writing {}: {e}", dest.display())))?;
            done += chunk.len() as u64;
            progress(done, total);
        }
        file.flush()
            .await
            .map_err(|e| Error::io(format!("writing {}: {e}", dest.display())))?;
        Ok(DownloadedFile {
            sha256: crate::checksum::hex_digest(hasher.finalize()),
            size: done,
        })
    }

    /// Resolve `repo`/`rref`/`selector` against the live API, filling the
    /// checksum from the API digest or a same-release sidecar/SHA256SUMS
    /// asset when the digest is absent. Returns the chosen release too
    /// (profile code needs it for sidecar cross-checks).
    pub async fn resolve_release(
        &self,
        repo: &Repo,
        rref: &Ref,
        selector: &AssetSelector,
    ) -> Result<(Release, Artifact)> {
        let releases = self.list_releases(repo).await?;
        let mut artifact = resolve_from_releases(&releases, repo, rref, selector)?;
        let release = crate::model::select_release(&releases, rref)?.clone();
        self.fill_checksum(&mut artifact, &release).await;
        Ok((release, artifact))
    }

    /// Resolve from an already-fetched release list (lock generation
    /// resolves one list per component, then many targets from it).
    pub async fn resolve_from(
        &self,
        releases: &[Release],
        repo: &Repo,
        rref: &Ref,
        selector: &AssetSelector,
    ) -> Result<(Release, Artifact)> {
        let mut artifact = resolve_from_releases(releases, repo, rref, selector)?;
        let release = crate::model::select_release(releases, rref)?.clone();
        self.fill_checksum(&mut artifact, &release).await;
        Ok((release, artifact))
    }

    /// Fill `artifact.sha256` from a same-release checksum asset when the
    /// API digest is missing. Best-effort: leaves `None` if no usable
    /// checksum asset exists (callers decide whether that is fatal).
    pub async fn fill_checksum(&self, artifact: &mut Artifact, release: &Release) {
        if artifact.sha256.is_some() {
            return;
        }
        // SHA256SUMS(.txt) first, then a dedicated <asset>.sha256 sidecar
        // (mirrors windows-headless's verify_archive_against_sums/parse_sums).
        for candidate in release.assets.iter() {
            let name = candidate.name.as_str();
            if name == "SHA256SUMS.txt" || name == "SHA256SUMS" {
                if let Ok(text) = self.download_text(&candidate.browser_download_url).await {
                    if let Some(hash) = parse_sha256sums(&text, &artifact.asset) {
                        artifact.sha256 = Some(hash);
                        artifact.checksum_source = Some(ChecksumSource::Sha256Sums);
                        return;
                    }
                }
            }
        }
        let sidecar_name = format!("{}.sha256", artifact.asset);
        if let Ok(asset) = select_asset(release, &AssetSelector::Exact(sidecar_name)) {
            if let Ok(text) = self.download_text(&asset.browser_download_url).await {
                if let Some(hash) = parse_sidecar(&text) {
                    artifact.sha256 = Some(hash);
                    artifact.checksum_source = Some(ChecksumSource::Sidecar);
                }
            }
        }
    }

    /// If the release ships a `<asset>.sha256` sidecar, require its hash to
    /// equal `expected`. Returns whether a sidecar was present and matched.
    /// This closes the trust-on-first-use gap for file-mirror assets such
    /// as virtio-win.iso (mirrors windows-headless `virtio_release_info`:
    /// sidecar must match the pin). Async because the sidecar is fetched.
    pub async fn verify_sidecar_matches(
        &self,
        release: &Release,
        asset_name: &str,
        expected: &str,
    ) -> Result<bool> {
        let sidecar_name = format!("{asset_name}.sha256");
        let Ok(asset) = select_asset(release, &AssetSelector::Exact(sidecar_name.clone())) else {
            return Ok(false);
        };
        let text = self.download_text(&asset.browser_download_url).await?;
        let Some(hash) = parse_sidecar(&text) else {
            return Err(Error::verification(format!(
                "sidecar {sidecar_name} in release {} contains no SHA-256",
                release.tag_name
            )));
        };
        if !hash.eq_ignore_ascii_case(expected) {
            return Err(Error::verification(format!(
                "sidecar {sidecar_name} hash {hash} != expected {expected} (release {})",
                release.tag_name
            )));
        }
        Ok(true)
    }
}

fn api_status_error(url: &str, status: reqwest::StatusCode) -> Error {
    // windows-headless convention: a 403 here is almost always the shared-IP
    // unauthenticated rate limit, not a missing repo.
    if status.as_u16() == 403 || status.as_u16() == 429 {
        Error::resolution(format!(
            "GitHub API {status} for {url} (rate-limited? retry with GITHUB_TOKEN set)"
        ))
    } else if status.as_u16() == 404 {
        Error::resolution(format!(
            "GitHub API 404 for {url} (repository or release not found)"
        ))
    } else if status.as_u16() == 401 {
        Error::resolution(format!("GitHub API 401 for {url} (bad token?)"))
    } else {
        Error::resolution(format!("GitHub API {status} for {url}"))
    }
}

/// Convenience constructor used by profile code to turn a chosen release +
/// asset into an artifact whose checksum may still need filling.
pub fn artifact_for(release: &Release, repo: &Repo, selector: &AssetSelector) -> Result<Artifact> {
    Ok(artifact_from(
        repo,
        release,
        select_asset(release, selector)?,
    ))
}

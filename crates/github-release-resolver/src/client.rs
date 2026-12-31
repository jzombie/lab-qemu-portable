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
//!   persistent under the caller's cache-manager root when a file is
//!   given (see [`GithubClient::with_cache_file`]), or process-scoped
//!   under the discovered `.cache` when none is.
//! * Large asset downloads are streaming GETs with `CacheBypass` (the
//!   middleware cache never buffers multi-hundred-MB bodies), hashed
//!   on the fly — no HEAD probes against release asset URLs.
//!
//! Note: reqwest-drive's store is thread-safe within a process but not
//! multi-process safe for concurrent writers to the same file: the
//! `simd-r-drive` handle keeps an in-memory index, tail offset, and
//! mmap for its whole lifetime, so a per-request lock cannot help —
//! any lock must wrap the entire handle lifetime. That invariant now
//! belongs to `simd-r-drive` itself: `DataStore::open` (0.18.0-alpha)
//! acquires an exclusive, non-blocking sidecar lock before opening
//! the store, holds it for the handle's lifetime, and fails fast with
//! a typed `DataStoreError::Locked` on contention (no retry loop).
//! `cache-manager` stays out of it (layout only). This crate applies
//! the contention policy in [`GithubClient::with_cache_file`]:
//! `Locked` → ephemeral sibling store in the same directory (never
//! ambient cache discovery — an explicit `cache_file`/`--cache-dir`
//! must stay authoritative); a corrupt store (the HTTP cache is
//! disposable) → reset once and retry, then ephemeral. (The advisory
//! lock in [`crate::ensure_cached`] is a separate pattern: it
//! serializes artifact installs, not the store.)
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
use serde::Deserialize;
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

/// Deletes an ephemeral sibling cache store (and its lock sidecar) on
/// drop. Held as the last field of [`GithubClient`] so the HTTP client
/// (and its `Arc<DataStore>`) drops first.
struct EphemeralCleanup(std::path::PathBuf);

impl Drop for EphemeralCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(simd_r_drive::DataStore::lock_path_for(&self.0));
    }
}

/// Open a uniquely-named ephemeral store inside `parent` (the explicit
/// cache directory — fallbacks must never escape to ambient cache
/// discovery when the caller pinned a location).
fn open_ephemeral_store(
    parent: &Path,
) -> Result<(Arc<simd_r_drive::DataStore>, std::path::PathBuf)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut last_err: Option<String> = None;
    for _ in 0..16 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        // pid + counter + wall-clock nanos: a recycled pid must not
        // collide with a crashed predecessor's remnant (same scheme
        // as fetch::fresh_stage).
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = parent.join(format!(
            ".reqwest-drive-ephemeral-{}-{nanos}-{n}.bin",
            std::process::id()
        ));
        match simd_r_drive::DataStore::open(&path) {
            Ok(store) => return Ok((Arc::new(store), path)),
            Err(simd_r_drive::DataStoreError::Locked(_)) => continue,
            Err(e) => {
                // Corrupt remnant at a recycled name: unlink and try
                // the next candidate instead of aborting.
                let _ = std::fs::remove_file(&path);
                last_err = Some(format!("{}: {e}", path.display()));
                continue;
            }
        }
    }
    Err(Error::io(format!(
        "could not allocate an ephemeral reqwest-drive cache file in cache dir{}",
        last_err
            .map(|e| format!(" (last error opening {e})"))
            .unwrap_or_default()
    )))
}

/// Reset a corrupt persistent store under its OWN sidecar lock:
/// acquire `cache_storage.bin.lock` (non-blocking) first, unlink the
/// store only while holding it, then release so `DataStore::open` can
/// take the lock on a fresh file. Returns `false` when another
/// process/handle holds the lock (or the lock file cannot be opened)
/// — callers then go straight to the ephemeral fallback instead of
/// unlinking a live store another process just recreated.
fn try_reset_store(cache_file: &Path) -> bool {
    let lock_path = simd_r_drive::DataStore::lock_path_for(cache_file);
    let Ok(lock_file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock_path)
    else {
        return false;
    };
    match fs4::FileExt::try_lock(&lock_file) {
        Ok(()) => {
            let _ = std::fs::remove_file(cache_file);
            true // lock_file drops here, releasing the sidecar lock
        }
        Err(fs4::TryLockError::WouldBlock) => false,
        Err(fs4::TryLockError::Error(_)) => false,
    }
}

pub struct GithubClient {
    base_url: String,
    token: Option<String>,
    http: ClientWithMiddleware,
    /// Cleanup guard for an ephemeral sibling store; declared last so
    /// it drops after `http` (store arcs released first).
    #[allow(dead_code)]
    ephemeral_cleanup: Option<EphemeralCleanup>,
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
            ephemeral_cleanup: None,
        })
    }

    /// Client with a persistent reqwest-drive cache file (typically
    /// `<cache-root>/reqwest-drive/cache_storage.bin` via cache-manager,
    /// so API responses survive across CLI invocations). Parent directory
    /// is created if missing.
    ///
    /// Multi-process safety is native: `simd-r-drive`'s
    /// `DataStore::open` takes an exclusive, non-blocking sidecar lock
    /// (`<cache>.lock`) before opening the store and holds it for the
    /// handle's lifetime, failing fast with `DataStoreError::Locked`
    /// when another handle/process owns the file. This constructor
    /// applies the contention/corruption policy, always inside the
    /// explicit cache directory: on `Locked` it falls back to a unique
    /// ephemeral sibling store (parallel runs stay correct, unblocked,
    /// and inside `--cache-dir`; sequential runs keep the persistent
    /// cache); on any other open error the disposable HTTP cache file
    /// is reset once and retried, then the ephemeral fallback. The
    /// store is opened directly here — rather than via
    /// `init_cache_with_throttle`, whose `DriveCache::new` panics on
    /// `Locked` — and handed to reqwest-drive via
    /// `init_cache_with_drive_and_throttle`.
    pub fn with_cache_file(
        token: Option<String>,
        base_url: &str,
        cache_file: &Path,
    ) -> Result<Self> {
        if let Some(parent) = cache_file.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    Error::io(format!(
                        "creating reqwest-drive cache dir {}: {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        let parent = cache_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let ephemeral = |parent: &Path| -> Result<(
            Arc<DriveCache>,
            Arc<DriveThrottleBackoff>,
            Option<EphemeralCleanup>,
        )> {
            let (store, path) = open_ephemeral_store(parent)?;
            Ok((
                reqwest_drive::init_cache_with_drive_and_throttle(
                    store,
                    cache_policy(),
                    throttle_policy(),
                ),
                Some(EphemeralCleanup(path)),
            ))
            .map(|(pair, cleanup)| (pair.0, pair.1, cleanup))
        };
        let persistent = |store: simd_r_drive::DataStore| {
            let (cache, throttle) = reqwest_drive::init_cache_with_drive_and_throttle(
                Arc::new(store),
                cache_policy(),
                throttle_policy(),
            );
            (cache, throttle, None)
        };
        let (cache, throttle, ephemeral_cleanup) = match simd_r_drive::DataStore::open(cache_file) {
            Ok(store) => persistent(store),
            Err(simd_r_drive::DataStoreError::Locked(_)) => ephemeral(&parent)?,
            Err(first_err) => {
                // Disposable HTTP cache (truncated/corrupt/format-
                // skewed): reset once and retry before giving up —
                // but only under the store's sidecar lock, so a
                // concurrent process's freshly recreated store is
                // never unlinked out from under it.
                if !try_reset_store(cache_file) {
                    match ephemeral(&parent) {
                        Ok(v) => v,
                        Err(eph_err) => {
                            return Err(Error::io(format!(
                                "opening reqwest-drive cache {} failed ({first_err}); store reset skipped (locked by another process); ephemeral fallback failed ({eph_err})",
                                cache_file.display()
                            )));
                        }
                    }
                } else {
                    match simd_r_drive::DataStore::open(cache_file) {
                        Ok(store) => persistent(store),
                        Err(simd_r_drive::DataStoreError::Locked(_)) => ephemeral(&parent)?,
                        Err(second_err) => match ephemeral(&parent) {
                            Ok(v) => v,
                            Err(eph_err) => {
                                return Err(Error::io(format!(
                                    "opening reqwest-drive cache {} failed ({first_err}); reset retry failed ({second_err}); ephemeral fallback failed ({eph_err})",
                                    cache_file.display()
                                )));
                            }
                        },
                    }
                }
            }
        };
        Ok(GithubClient {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            http: http_client(cache, throttle)?,
            ephemeral_cleanup,
        })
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

    /// List all releases of `repo` (paginated, capped at
    /// [`MAX_RELEASE_PAGES`] pages). Small responses ride the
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
            if page >= MAX_RELEASE_PAGES {
                return Err(Error::resolution(format!(
                    "listing releases for {repo}: exceeded {MAX_RELEASE_PAGES} pages ({} releases); refusing to paginate further",
                    out.len()
                )));
            }
            page += 1;
        }
        Ok(out)
    }

    /// Resolve a tag to the commit it ultimately points at, via the
    /// Git Database API (`git/ref/tags/<tag>`, following `git/tags/<sha>`
    /// while the object type is `tag`). Lightweight tags cost one GET,
    /// annotated tags one per dereference hop (capped, see
    /// `MAX_TAG_DEREFS`). Works for tags with no release attached.
    ///
    /// This is deliberately *not* the release body's `target_commitish`:
    /// that field records what a release was aimed at and is a branch
    /// name (`"main"`) for releases created with `--target`, not the
    /// tagged commit. Callers pinning a GitHub Action by commit SHA
    /// (immutable, unlike the movable tag) need this resolved value.
    /// Responses ride the reqwest-drive cache like release lists.
    pub async fn resolve_tag_commit(&self, repo: &Repo, tag: &str) -> Result<String> {
        if tag.is_empty() {
            return Err(Error::resolution("tag is empty"));
        }
        let mut url = format!(
            "{}/repos/{}/{}/git/ref/tags/{}",
            self.base_url,
            repo.owner,
            repo.name,
            encode_tag_path(tag)
        );
        for _ in 0..=MAX_TAG_DEREFS {
            let object = self.get_git_object(&url).await?;
            validate_object_sha(&object.sha, &url)?;
            match object.object_type.as_str() {
                "commit" => return Ok(object.sha),
                "tag" => {
                    url = format!(
                        "{}/repos/{}/{}/git/tags/{}",
                        self.base_url, repo.owner, repo.name, object.sha
                    );
                }
                other => {
                    return Err(Error::resolution(format!(
                        "tag {tag:?} in {repo} points at a {other:?} object ({url}), not a commit or tag"
                    )));
                }
            }
        }
        Err(Error::resolution(format!(
            "tag {tag:?} in {repo} exceeded {MAX_TAG_DEREFS} annotated-tag dereferences (cyclic tag chain?)"
        )))
    }

    /// GET one Git Database object response (`git/ref/...` or
    /// `git/tags/...`; both carry the target under `.object`).
    async fn get_git_object(&self, url: &str) -> Result<GitObject> {
        let resp = self
            .api_request(url)
            .send()
            .await
            .map_err(|e| Error::download(format!("GET {url}: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(api_status_error(url, status));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| Error::download(format!("reading {url}: {e}")))?;
        let parsed: GitObjectResponse = serde_json::from_str(&text).map_err(|e| {
            Error::resolution(format!("parsing git object response for {url}: {e}"))
        })?;
        Ok(parsed.object)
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
        // Only send credentials to the API origin itself, never to the
        // redirect target (S3 etc.). Origin comparison, not a string
        // prefix match: `https://api.github.com.evil.com/...` must not
        // receive the token just because it starts with the base URL.
        if let Some(token) = &self.token {
            if same_origin(&self.base_url, url) {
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

/// Cap on annotated-tag dereference hops in
/// [`GithubClient::resolve_tag_commit`]: real chains are one hop; the
/// cap turns a cyclic/malformed server response into a resolution
/// error instead of an infinite loop.
const MAX_TAG_DEREFS: usize = 10;

/// Cap on release-list pagination in [`GithubClient::list_releases`]:
/// 50 pages at 100 per page covers 5000 releases. The cap turns a
/// hostile or misconfigured API endpoint that always returns a full
/// page into a resolution error instead of unbounded memory growth
/// and rate-limit exhaustion.
const MAX_RELEASE_PAGES: u32 = 50;

/// Whether `url` shares an origin (scheme, host, port) with
/// `base_url`. Used to decide whether the bearer token may be sent:
/// a string-prefix check would let `https://api.github.com.evil.com`
/// match a base of `https://api.github.com` and leak the token to an
/// attacker-controlled host. Unparseable URLs never match.
fn same_origin(base_url: &str, url: &str) -> bool {
    let (Ok(base), Ok(target)) = (reqwest::Url::parse(base_url), reqwest::Url::parse(url)) else {
        return false;
    };
    base.scheme() == target.scheme()
        && base.host_str() == target.host_str()
        && base.port_or_known_default() == target.port_or_known_default()
}

#[derive(Debug, Deserialize)]
struct GitObjectResponse {
    object: GitObject,
}

#[derive(Debug, Deserialize)]
struct GitObject {
    sha: String,
    #[serde(rename = "type")]
    object_type: String,
}

/// Object SHAs are 40-hex (SHA-1 repos) or 64-hex (SHA-256 repos);
/// anything else is a malformed (or hostile) response we must not
/// feed back into a follow-up URL.
fn validate_object_sha(sha: &str, url: &str) -> Result<()> {
    let ok = (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|b| b.is_ascii_hexdigit());
    if ok {
        Ok(())
    } else {
        Err(Error::resolution(format!(
            "malformed object SHA {sha:?} in git response for {url}"
        )))
    }
}

/// Percent-encode a tag for the `git/ref/tags/<tag>` path: `/` stays a
/// separator (tags like `rel/v1` are nested refs), every other byte
/// outside the RFC 3986 unreserved set is `%XX`-escaped per UTF-8 byte.
fn encode_tag_path(tag: &str) -> String {
    tag.split('/')
        .map(|segment| {
            segment
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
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
    artifact_from(repo, release, select_asset(release, selector)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn same_origin_requires_scheme_host_and_port() {
        let base = "https://api.github.com";
        assert!(same_origin(
            base,
            "https://api.github.com/repos/a/b/releases"
        ));
        assert!(same_origin(base, "https://api.github.com:443/x"));
        // Prefix lookalike: a hostile host must never receive the token.
        assert!(!same_origin(base, "https://api.github.com.evil.com/x"));
        assert!(!same_origin(base, "http://api.github.com/x"));
        assert!(!same_origin(base, "https://api.github.com:8443/x"));
        assert!(!same_origin(base, "not a url"));
        assert!(!same_origin("not a url", "https://api.github.com/x"));
    }

    #[test]
    fn encode_tag_path_keeps_unreserved_and_slashes() {
        assert_eq!(encode_tag_path("v0.58.0-alpha"), "v0.58.0-alpha");
        assert_eq!(encode_tag_path("rel/v1"), "rel/v1");
        assert_eq!(encode_tag_path("qemu-v11.1.4-77"), "qemu-v11.1.4-77");
    }

    #[test]
    fn encode_tag_path_escapes_reserved_and_utf8_bytes() {
        assert_eq!(encode_tag_path("v1+build x"), "v1%2Bbuild%20x");
        assert_eq!(encode_tag_path("v1?y#z"), "v1%3Fy%23z");
        // U+00E9 (é) is two UTF-8 bytes, escaped byte-by-byte.
        assert_eq!(encode_tag_path("caf\u{e9}"), "caf%C3%A9");
    }

    #[test]
    fn validate_object_sha_accepts_sha1_and_sha256_hex() {
        let url = "http://fixture/x";
        assert!(validate_object_sha(&"a".repeat(40), url).is_ok());
        assert!(validate_object_sha(&"0123456789abcdef".repeat(4), url).is_ok());
        assert_eq!(
            validate_object_sha("not-a-sha", url).unwrap_err().kind(),
            ErrorKind::Resolution
        );
        assert!(validate_object_sha(&"g".repeat(40), url).is_err());
        assert!(validate_object_sha(&"a".repeat(39), url).is_err());
        assert!(validate_object_sha("../evil", url).is_err());
    }

    #[test]
    fn git_object_response_parses_ref_and_tag_shapes() {
        // git/ref/tags/<tag> shape (lightweight: type=commit directly).
        let parsed: GitObjectResponse = serde_json::from_str(
            r#"{"ref":"refs/tags/v1","object":{"sha":"abc","type":"commit","url":"http://x"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.object.sha, "abc");
        assert_eq!(parsed.object.object_type, "commit");
        // git/tags/<sha> shape (annotated tag object pointing onward).
        let parsed: GitObjectResponse = serde_json::from_str(
            r#"{"sha":"abc","tag":"v1","object":{"sha":"def","type":"tag","url":"http://x"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.object.sha, "def");
        assert_eq!(parsed.object.object_type, "tag");
    }
}

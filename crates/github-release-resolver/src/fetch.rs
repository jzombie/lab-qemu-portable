//! Verified caching, following windows-headless's proven shape,
//! generalized and hardened per the resolver spec:
//!
//! * strict completeness fast path — a destination is reused with zero
//!   network only when it holds both the verified kept archive
//!   (`.artifact/<asset>`) and its provenance marker (`.github-release-resolver.json`);
//!   anything else is incomplete and gets replaced by a fresh install;
//! * download streams to a staging dir inside the cache root (same
//!   filesystem), hashing on the fly; the digest is verified before
//!   anything is extracted, and a mismatch discards the staged file;
//! * extraction is the safe extractor in [`crate::extract`], followed by
//!   cache-manager's writable-tree sweep (release tarballs ship 0444
//!   members; without the sweep later deletion/rotation breaks);
//! * the verified archive is kept under `<dest>/.artifact/` so `verify`
//!   can re-hash it later;
//! * install is an atomic rename into place under an advisory file lock,
//!   so concurrent runs never race.

use crate::checksum::sha256_file_async;
use crate::client::GithubClient;
use crate::error::{Error, Result};
use crate::extract::{extract_archive, is_archive_asset, ExtractOptions};
use crate::model::{Artifact, ChecksumSource};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct EnsureRequest<'a> {
    pub artifact: Artifact,
    /// Final cache destination directory for this artifact.
    pub dest_dir: PathBuf,
    /// Trust-root checksum (lock entry). Takes precedence over the
    /// artifact's API/sidecar checksum.
    pub expected_sha256: Option<String>,
    /// Allow computing the checksum on first download (trust-on-first-use).
    /// Only for explicit lock/update steps — never for locked fetches.
    pub allow_tofu_compute: bool,
    pub extract_options: ExtractOptions,
    /// Extra completeness requirements, caller-defined: each inner vec
    /// is a set of alternative paths RELATIVE to `dest_dir` for ONE
    /// required file (e.g. the extracted binaries a profile expects).
    /// A destination counts as complete only when every group has at
    /// least one existing file — so a tree whose binaries were deleted
    /// (kept archive + marker intact) self-heals via re-download
    /// instead of reporting a broken cache hit.
    pub required_files: Vec<Vec<PathBuf>>,
    pub progress: Option<&'a mut dyn FnMut(u64, u64)>,
}

impl<'a> EnsureRequest<'a> {
    pub fn new(artifact: Artifact, dest_dir: PathBuf) -> Self {
        EnsureRequest {
            artifact,
            dest_dir,
            expected_sha256: None,
            allow_tofu_compute: false,
            extract_options: ExtractOptions::default(),
            required_files: Vec::new(),
            progress: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Fetched {
    pub artifact: Artifact,
    pub dest_dir: PathBuf,
    /// Downloaded archive kept under `<dest>/.artifact/<asset>` (archives
    /// only; plain files live at `<dest>/<asset>`).
    pub archive_path: Option<PathBuf>,
    pub extracted: bool,
    pub already_cached: bool,
    /// Effective verified SHA-256, when known.
    pub sha256: Option<String>,
    pub checksum_source: Option<ChecksumSource>,
}

/// Filename (inside the extracted tree) recording provenance of a cached
/// artifact, mirroring the BUILD-INFO convention of lab-qemu-portable.
pub const MARKER_FILE: &str = ".github-release-resolver.json";

fn effective_sha256(req: &EnsureRequest) -> Option<(String, ChecksumSource)> {
    if let Some(s) = &req.expected_sha256 {
        return Some((s.clone(), ChecksumSource::Lock));
    }
    match (&req.artifact.sha256, req.artifact.checksum_source) {
        (Some(s), Some(src)) => Some((s.clone(), src)),
        (Some(s), None) => Some((s.clone(), ChecksumSource::ApiDigest)),
        _ => None,
    }
}

/// Provenance-marker check: the marker records the SHA-256 verified at
/// install time. It counts toward completeness only when it parses and
/// (when an expected digest is known) matches it.
pub fn marker_matches(dest: &Path, expected: Option<&str>) -> bool {
    let Ok(text) = std::fs::read_to_string(dest.join(MARKER_FILE)) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let Some(sha) = value.get("sha256").and_then(|s| s.as_str()) else {
        return false;
    };
    match expected {
        Some(expected) => sha.eq_ignore_ascii_case(expected),
        None => true,
    }
}

/// Strict cache-completeness gate. Non-emptiness alone is NEVER enough
/// (a stray `.DS_Store` or half-extracted tree must not read as a hit):
/// * archives: BOTH the kept `.artifact/<asset>` AND a valid provenance
///   marker for the expected digest;
/// * plain files: `<dest>/<asset>` itself present (its digest is then
///   re-verified by the caller when one is expected).
///
/// Anything else non-empty is incomplete and gets replaced by a fresh
/// verified install.
fn dest_complete(
    req: &EnsureRequest<'_>,
    dest: &Path,
    is_archive: bool,
    archive_path: &Option<PathBuf>,
    effective: &Option<(String, ChecksumSource)>,
) -> bool {
    let base_complete = if is_archive {
        archive_path
            .as_ref()
            .map(|ap| ap.is_file())
            .unwrap_or(false)
            && marker_matches(dest, effective.as_ref().map(|(s, _)| s.as_str()))
    } else {
        dest.join(&req.artifact.asset).is_file()
    };
    // Caller-required extracted files (e.g. profile binaries): a tree
    // missing them is incomplete even with archive + marker intact.
    base_complete
        && req
            .required_files
            .iter()
            .all(|alts| alts.iter().any(|rel| dest.join(rel).is_file()))
}

struct LockGuard {
    file: std::fs::File,
}
impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs4::FileExt::unlock(&self.file);
    }
}

async fn acquire_lock(dest_dir: &Path) -> Result<LockGuard> {
    let parent = dest_dir
        .parent()
        .ok_or_else(|| Error::io("cache destination has no parent"))?
        .to_path_buf();
    let lock_dir = parent.join(".locks");
    tokio::fs::create_dir_all(&lock_dir)
        .await
        .map_err(|e| Error::io(format!("creating lock dir {}: {e}", lock_dir.display())))?;
    let key = crate::checksum::sha256_hex(dest_dir.to_string_lossy().as_bytes());
    let lock_path = lock_dir.join(format!("{key}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock_path)
        .map_err(|e| Error::io(format!("opening cache lock {}: {e}", lock_path.display())))?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => return Ok(LockGuard { file }),
            Err(fs4::TryLockError::WouldBlock) => {
                if Instant::now() > deadline {
                    return Err(Error::io(format!(
                        "timed out waiting for cache lock {} (another resolver process is running?)",
                        lock_path.display()
                    )));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(fs4::TryLockError::Error(e)) => {
                return Err(Error::io(format!(
                    "locking cache lock {}: {e}",
                    lock_path.display()
                )))
            }
        }
    }
}

struct StageGuard {
    path: PathBuf,
}
impl Drop for StageGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fresh_stage(parent: &Path) -> Result<StageGuard> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = parent.join(format!(".staging-{}-{nanos}-{n}", std::process::id()));
        if std::fs::create_dir(&path).is_ok() {
            return Ok(StageGuard { path });
        }
    }
    Err(Error::io(format!(
        "could not create staging directory under {}",
        parent.display()
    )))
}

/// Ensure `req.artifact` is present, verified, and (for archives) safely
/// extracted at `dest_dir`. Idempotent: a complete destination is reused
/// (with its kept archive re-verified when a checksum is expected), which
/// is what makes locked fetches work offline against existing caches.
pub async fn ensure_cached(client: &GithubClient, mut req: EnsureRequest<'_>) -> Result<Fetched> {
    // Defense in depth (also enforced in `artifact_from`): artifacts
    // built by hand from a lockfile must not be able to aim the
    // pre-verification download outside the staging dir via a crafted
    // asset name (`../../x`, absolute paths, drive prefixes).
    crate::model::validate_single_component(&req.artifact.asset, "asset name")?;
    let dest_dir = req.dest_dir.clone();
    let parent = dest_dir
        .parent()
        .ok_or_else(|| Error::io("cache destination has no parent"))?
        .to_path_buf();
    tokio::fs::create_dir_all(&parent)
        .await
        .map_err(|e| Error::io(format!("creating {}: {e}", parent.display())))?;
    let _lock = acquire_lock(&dest_dir).await?;
    let effective = effective_sha256(&req);
    let is_archive = is_archive_asset(&req.artifact.asset);
    let archive_path = if is_archive {
        Some(dest_dir.join(".artifact").join(&req.artifact.asset))
    } else {
        None
    };

    if dest_complete(&req, &dest_dir, is_archive, &archive_path, &effective) {
        // Re-verify the cached bytes when we have a checksum to check
        // against (completeness above already required archive + marker,
        // or the plain file itself). A mismatch means the cache is
        // stale/corrupt: wipe it HERE, under the install lock, and fall
        // through to a fresh verified install below — one hash pass, no
        // unlocked caller-side wipe racing the lock (windows-headless
        // `download_if_missing` self-heal semantics). Unverified bytes
        // are never returned either way.
        let mut stale = false;
        if let (Some((expected, _)), Some(ap)) = (&effective, &archive_path) {
            if ap.is_file() {
                let actual = sha256_file_async(ap).await?;
                stale = !actual.eq_ignore_ascii_case(expected);
            }
        }
        if let (Some((expected, _)), None) = (&effective, &archive_path) {
            // Plain (non-archive) files: verify the file itself.
            let plain = dest_dir.join(&req.artifact.asset);
            if !plain.is_file() {
                stale = true;
            } else {
                let actual = sha256_file_async(&plain).await?;
                stale = !actual.eq_ignore_ascii_case(expected);
            }
        }
        if !stale {
            let mut artifact = req.artifact.clone();
            artifact.sha256 = effective
                .as_ref()
                .map(|(s, _)| s.clone())
                .or_else(|| artifact.sha256.clone());
            return Ok(Fetched {
                artifact,
                dest_dir: dest_dir.clone(),
                archive_path,
                extracted: is_archive,
                already_cached: true,
                sha256: effective.as_ref().map(|(s, _)| s.clone()),
                checksum_source: effective.as_ref().map(|(_, src)| *src),
            });
        }
        tokio::fs::remove_dir_all(&dest_dir).await.map_err(|e| {
            Error::io(format!(
                "removing stale cache dest {} after sha256 mismatch: {e}",
                dest_dir.display()
            ))
        })?;
    }

    let stage = fresh_stage(&parent)?;
    let tree = stage.path.join("tree");
    let dl = stage.path.join("download");
    tokio::fs::create_dir_all(&tree)
        .await
        .map_err(|e| Error::io(format!("creating staging dirs: {e}")))?;
    tokio::fs::create_dir_all(&dl)
        .await
        .map_err(|e| Error::io(format!("creating staging dirs: {e}")))?;
    let download_path = dl.join(&req.artifact.asset);

    let mut noop = |_done: u64, _total: u64| {};
    let default_progress: &mut dyn FnMut(u64, u64) = &mut noop;
    let progress: &mut dyn FnMut(u64, u64) = match req.progress.as_deref_mut() {
        Some(p) => p,
        None => default_progress,
    };
    let downloaded = client
        .download_to(&req.artifact.url, &download_path, progress)
        .await?;
    if req.artifact.size > 0 && downloaded.size != req.artifact.size {
        return Err(Error::verification(format!(
            "downloaded size mismatch for {}: expected {} bytes, got {}",
            req.artifact.asset, req.artifact.size, downloaded.size
        )));
    }

    let (sha256, source) = match &effective {
        Some((expected, src)) => {
            // Digest was computed streaming during download; on mismatch
            // the staged file dies with the StageGuard (never installed).
            if !downloaded.sha256.eq_ignore_ascii_case(expected) {
                return Err(Error::verification(format!(
                    "sha256 mismatch for {}: expected {expected}, got {}",
                    req.artifact.asset, downloaded.sha256
                )));
            }
            (expected.clone(), *src)
        }
        None if req.allow_tofu_compute => (downloaded.sha256.clone(), ChecksumSource::Computed),
        None => {
            return Err(Error::verification(format!(
                "no checksum source for {} (lock entry, API digest, and sidecar all absent); refusing unverified fetch — run a lock/update step to pin it",
                req.artifact.asset
            )))
        }
    };

    if is_archive {
        let (archive, asset_name, tree2, opts) = (
            download_path.clone(),
            req.artifact.asset.clone(),
            tree.clone(),
            req.extract_options.clone(),
        );
        tokio::task::spawn_blocking(move || extract_archive(&archive, &asset_name, &tree2, &opts))
            .await
            .map_err(|e| Error::extraction(format!("extraction task failed: {e}")))??;
        // cache-manager sweep: tar re-applies archived (often 0444) modes
        // during unpack; normalize so the tree stays deletable/updatable.
        cache_manager::ensure_writable_tree(&tree).map_err(|e| {
            Error::io(format!(
                "normalizing extracted tree {}: {e}",
                tree.display()
            ))
        })?;
        let artifact_dir = tree.join(".artifact");
        tokio::fs::create_dir_all(&artifact_dir)
            .await
            .map_err(|e| Error::io(format!("creating .artifact dir: {e}")))?;
        tokio::fs::rename(&download_path, artifact_dir.join(&req.artifact.asset))
            .await
            .map_err(|e| Error::io(format!("keeping verified archive: {e}")))?;
    } else {
        tokio::fs::rename(&download_path, tree.join(&req.artifact.asset))
            .await
            .map_err(|e| Error::io(format!("caching file asset: {e}")))?;
    }

    let mut artifact = req.artifact.clone();
    artifact.sha256 = Some(sha256.clone());
    artifact.checksum_source = Some(source);
    let marker = serde_json::json!({
        "repo": artifact.repo,
        "tag": artifact.tag,
        "asset": artifact.asset,
        "url": artifact.url,
        "size": artifact.size,
        "sha256": sha256,
        "checksum_source": source.as_str(),
    });
    let marker_path = tree.join(MARKER_FILE);
    tokio::fs::write(
        &marker_path,
        format!("{}\n", serde_json::to_string_pretty(&marker).unwrap()),
    )
    .await
    .map_err(|e| Error::io(format!("writing cache marker: {e}")))?;

    if dest_complete(&req, &dest_dir, is_archive, &archive_path, &effective) {
        // Another process won the race despite the lock (or a complete
        // tree appeared); keep theirs.
        return Ok(Fetched {
            artifact,
            dest_dir: dest_dir.clone(),
            archive_path,
            extracted: is_archive,
            already_cached: true,
            sha256: Some(sha256),
            checksum_source: Some(source),
        });
    }
    // Never commit a staged tree that lacks caller-required files (e.g.
    // an archive whose layout changed so the expected binaries are
    // absent): check BEFORE dest_dir is touched, so a bad archive
    // cannot evict a previously good cache and return Ok to callers.
    let missing_required: Vec<String> = req
        .required_files
        .iter()
        .filter(|alts| !alts.iter().any(|rel| tree.join(rel).is_file()))
        .map(|alts| {
            alts.first()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        })
        .collect();
    if !missing_required.is_empty() {
        return Err(Error::extraction(format!(
            "extracted tree for {} is missing required file(s): {} (archive layout changed?)",
            req.artifact.asset,
            missing_required.join(", ")
        )));
    }
    // Windows cannot rename a directory onto an existing (even empty)
    // directory, and callers may have pre-created the leaf. The
    // completeness check above already passed judgment: any directory
    // still at dest is empty or incomplete/stale (stray files, junk) —
    // cache-owned, so remove it under the advisory lock before the
    // rename. A non-directory path at dest is a hard error, never
    // clobbered.
    match tokio::fs::symlink_metadata(&dest_dir).await {
        Ok(md) if md.is_dir() => {
            tokio::fs::remove_dir_all(&dest_dir).await.map_err(|e| {
                Error::io(format!(
                    "removing stale cache dest {} before install: {e}",
                    dest_dir.display()
                ))
            })?;
        }
        Ok(_) => {
            return Err(Error::io(format!(
                "cache destination {} exists and is not a directory; refusing to clobber",
                dest_dir.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(Error::io(format!(
                "inspecting cache destination {}: {e}",
                dest_dir.display()
            )));
        }
    }
    tokio::fs::rename(&tree, &dest_dir).await.map_err(|e| {
        Error::io(format!(
            "installing cache {} -> {}: {e}",
            tree.display(),
            dest_dir.display()
        ))
    })?;
    // StageGuard removes the (now empty-ish) staging shell.
    Ok(Fetched {
        artifact,
        dest_dir,
        archive_path,
        extracted: is_archive,
        already_cached: false,
        sha256: Some(sha256),
        checksum_source: Some(source),
    })
}

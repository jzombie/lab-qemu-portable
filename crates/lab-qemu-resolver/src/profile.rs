//! Profile operations: pin interpretation, live resolution, lock
//! generation, locked/live fetch, cached-tree location (`paths`), and
//! verification. All of it sits on the generic core
//! (`github-release-resolver`) + cache-manager groups.

use crate::lockfile::{ComponentLock, GithubEntry, LockedArtifact, Lockfile, ANY_TARGET};
use crate::targets::{asset_pattern, Component, HostTarget, RELEASE_REPO};
use cache_manager::CacheRoot;
use github_release_resolver::{
    ensure_cached, sha256_file_async, Artifact, AssetSelector, EnsureRequest, Error, GithubClient,
    Ref, Repo, Result,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn release_repo() -> Result<Repo> {
    Repo::parse(RELEASE_REPO)
}

// ---------------------------------------------------------------------------
// Pin interpretation
// ---------------------------------------------------------------------------

/// How a bare profile `--pin` string maps to a core [`Ref`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinSpec {
    Exact(String),
    /// Series prefix: newest matching rebuild (`qemu-v11.1.4` ->
    /// `qemu-v11.1.4-77`).
    Series(String),
    /// Newest of the whole stream (`qemu-v*`).
    StreamLatest(String),
}

impl PinSpec {
    pub fn to_ref(&self) -> Ref {
        match self {
            PinSpec::Exact(t) => Ref::Exact(t.clone()),
            PinSpec::Series(p) => Ref::LatestByPrefix(p.clone()),
            PinSpec::StreamLatest(p) => Ref::LatestByPrefix(p.clone()),
        }
    }
}

/// Interpret a pin for a component stream:
///
/// * `latest` -> newest release of the stream;
/// * `exact:<tag>` / `series:<prefix>` -> explicit (overrides heuristics);
/// * a pin ending in `-<digits>` whose head contains the stream prefix
///   (rebuild tag `qemu-v11.1.4-77`, dated tag `drivers-20261221`) -> exact;
/// * anything else (`qemu-v11.1.4`, `wimlib-v1.14.5`) -> series prefix,
///   newest rebuild wins.
pub fn interpret_pin(component: Component, pin: &str) -> PinSpec {
    let pin = pin.trim();
    if pin == "latest" {
        return PinSpec::StreamLatest(component.stream_prefix().to_string());
    }
    if let Some(rest) = pin.strip_prefix("exact:") {
        return PinSpec::Exact(rest.to_string());
    }
    if let Some(rest) = pin.strip_prefix("series:") {
        return PinSpec::Series(rest.to_string());
    }
    if pin_looks_exact(component, pin) {
        PinSpec::Exact(pin.to_string())
    } else {
        PinSpec::Series(pin.to_string())
    }
}

fn pin_looks_exact(component: Component, pin: &str) -> bool {
    // Trailing `-<digits>`: rebuild suffix (`-77`) or a full date tag whose
    // date itself is the trailing digit run (`drivers-20261221`).
    let Some(dash) = pin.rfind('-') else {
        return false;
    };
    let (_head, tail) = pin.split_at(dash);
    let tail = &tail[1..];
    if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    // Series names must at least start with the stream prefix; a bare
    // prefix like `qemu-v11.1` has no trailing -digits and falls through
    // to Series above (its last '-' precedes 'v11').
    pin.starts_with(component.stream_prefix())
}

// ---------------------------------------------------------------------------
// Live resolution
// ---------------------------------------------------------------------------

fn selector_for(component: Component, target: HostTarget) -> Result<AssetSelector> {
    asset_pattern(component, target)
        .map(|p| {
            if p.contains('*') {
                AssetSelector::Glob(p.to_string())
            } else {
                AssetSelector::Exact(p.to_string())
            }
        })
        .ok_or_else(|| {
            Error::resolution(format!(
                "no {} build published for target {} (fail closed)",
                component.as_str(),
                target.as_str()
            ))
        })
}

/// Resolve one component+target live. Checksum comes from the API digest
/// or same-release sidecar/SHA256SUMS (core `fill_checksum`); for
/// virtio-win the live `virtio-win.iso.sha256` sidecar, when present,
/// must additionally match that hash.
pub async fn resolve_live(
    client: &GithubClient,
    component: Component,
    pin: &str,
    target: HostTarget,
) -> Result<(github_release_resolver::Release, Artifact)> {
    let selector = selector_for(component, target)?;
    let spec = interpret_pin(component, pin);
    let (release, artifact) = client
        .resolve_release(&release_repo()?, &spec.to_ref(), &selector)
        .await?;
    if component == Component::VirtioWin {
        if let Some(sha) = &artifact.sha256 {
            client
                .verify_sidecar_matches(&release, &artifact.asset, sha)
                .await?;
        }
    }
    Ok((release, artifact))
}

// ---------------------------------------------------------------------------
// Cache layout + binary location (`paths`)
// ---------------------------------------------------------------------------

/// Extracted-tree dir for one component tag: `<root>/<group>/<tag>`
/// (e.g. `<root>/qemu-portable/qemu-v11.1.4-77/`), via cache-manager groups.
pub fn dest_dir(root: &CacheRoot, component: Component, tag: &str) -> PathBuf {
    root.group(component.cache_group())
        .subgroup(tag)
        .path()
        .to_path_buf()
}

/// Generic-passthrough cache dir: `<root>/gh/<owner>-<repo>/<tag>`.
pub fn gh_dest_dir(root: &CacheRoot, repo: &Repo, tag: &str) -> PathBuf {
    root.group("gh")
        .subgroup(format!("{}-{}", repo.owner, repo.name))
        .subgroup(tag)
        .path()
        .to_path_buf()
}

fn candidate_dests(
    root: &CacheRoot,
    component: Component,
    lock: Option<&Lockfile>,
) -> Vec<PathBuf> {
    if let Some(lock) = lock {
        if let Ok(tag) = lock.tag(component) {
            return vec![dest_dir(root, component, tag)];
        }
    }
    // No lock: every cached tag dir, newest tag name first.
    let group = root.group(component.cache_group()).path().to_path_buf();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&group)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    dirs.sort_by(|a, b| b.cmp(a));
    dirs
}

fn find_named(dest: &Path, filename: &str, inner_dir: &str) -> Option<PathBuf> {
    // Established layouts first (fast path, no walk):
    //   <dest>/<inner>/bin/<name>   (linux/macos archives: qemu-portable/bin/…)
    //   <dest>/bin/<name>           (inner dir stripped by older extractors)
    //   <dest>/<inner>/<name>       (windows archives: exes at inner top level)
    //   <dest>/<name>
    let candidates = [
        dest.join(inner_dir).join("bin").join(filename),
        dest.join("bin").join(filename),
        dest.join(inner_dir).join(filename),
        dest.join(filename),
    ];
    for c in &candidates {
        if c.is_file() {
            return Some(c.clone());
        }
    }
    // Fallback: bounded walk (depth <= 3) for legacy/nested trees.
    fn walk(dir: &Path, depth: usize, filename: &str) -> Option<PathBuf> {
        if depth == 0 {
            return None;
        }
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_file() && entry.file_name().to_string_lossy() == filename {
                return Some(p);
            }
            if p.is_dir() && !entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                if let Some(found) = walk(&p, depth - 1, filename) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(dest, 3, filename)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LocatedPaths {
    pub qemu_system: Option<PathBuf>,
    pub qemu_img: Option<PathBuf>,
    pub wimlib_imagex: Option<PathBuf>,
    pub virtio_iso: Option<PathBuf>,
}

impl LocatedPaths {
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if self.qemu_system.is_none() {
            m.push("qemu_system");
        }
        if self.qemu_img.is_none() {
            m.push("qemu_img");
        }
        if self.wimlib_imagex.is_none() {
            m.push("wimlib_imagex");
        }
        if self.virtio_iso.is_none() {
            m.push("virtio_iso");
        }
        m
    }
    pub fn is_complete(&self) -> bool {
        self.missing().is_empty()
    }
    /// The stable `paths --json` shape.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "qemu_system": opt_path(&self.qemu_system),
            "qemu_img": opt_path(&self.qemu_img),
            "wimlib_imagex": opt_path(&self.wimlib_imagex),
            "virtio_iso": opt_path(&self.virtio_iso),
        })
    }
}

fn opt_path(p: &Option<PathBuf>) -> Option<String> {
    p.as_ref().map(|x| x.to_string_lossy().into_owned())
}

/// Locate already-cached binaries. Never downloads. With a lock, exact
/// per-component tag dirs are consulted; legacy windows-headless trees
/// under the same root are found too (including its unversioned
/// `<root>/iso/virtio-win.iso`).
pub fn locate_paths(root: &CacheRoot, target: HostTarget, lock: Option<&Lockfile>) -> LocatedPaths {
    let mut out = LocatedPaths::default();
    for dest in candidate_dests(root, Component::Qemu, lock) {
        if out.qemu_system.is_none() {
            out.qemu_system = find_named(&dest, &target.qemu_system_name(), "qemu-portable");
        }
        if out.qemu_img.is_none() {
            out.qemu_img = find_named(&dest, &target.qemu_img_name(), "qemu-portable");
        }
        if out.qemu_system.is_some() && out.qemu_img.is_some() {
            break;
        }
    }
    for dest in candidate_dests(root, Component::Wimlib, lock) {
        out.wimlib_imagex = find_named(&dest, &target.wimlib_imagex_name(), "wimlib-portable");
        if out.wimlib_imagex.is_some() {
            break;
        }
    }
    // virtio-win.iso: versioned cache first, then legacy locations.
    let mut virtio_candidates: Vec<PathBuf> = candidate_dests(root, Component::VirtioWin, lock)
        .iter()
        .map(|d| d.join("virtio-win.iso"))
        .collect();
    virtio_candidates.push(root.group("iso").entry_path("virtio-win.iso"));
    virtio_candidates.push(root.path().join("virtio-win.iso"));
    for c in &virtio_candidates {
        if c.is_file() {
            out.virtio_iso = Some(c.clone());
            break;
        }
    }
    if out.virtio_iso.is_none() {
        for dest in candidate_dests(root, Component::VirtioWin, lock) {
            if let Some(p) = find_named(&dest, "virtio-win.iso", "") {
                out.virtio_iso = Some(p);
                break;
            }
        }
    }
    out
}

/// Sentinel check used by fetch fast paths (windows-headless validity =
/// sentinel binary presence).
pub fn component_sentinel(
    root: &CacheRoot,
    component: Component,
    tag: &str,
    target: HostTarget,
) -> Option<PathBuf> {
    let dest = dest_dir(root, component, tag);
    match component {
        Component::Qemu => find_named(&dest, &target.qemu_img_name(), "qemu-portable"),
        Component::Wimlib => find_named(&dest, &target.wimlib_imagex_name(), "wimlib-portable"),
        Component::VirtioWin => {
            let f = dest.join("virtio-win.iso");
            if f.is_file() {
                Some(f)
            } else {
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fetch (locked + live)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ProfileFetch {
    pub component: String,
    pub tag: String,
    pub target: String,
    pub file: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub cache_dir: PathBuf,
    pub extracted: bool,
    pub already_cached: bool,
}

fn artifact_from_locked(
    lock: &Lockfile,
    component: Component,
    target: HostTarget,
) -> Result<(String, LockedArtifact, Artifact)> {
    let locked = lock.artifact(component, target)?;
    let tag = lock.tag(component)?.to_string();
    let artifact = Artifact {
        repo: RELEASE_REPO.to_string(),
        tag: tag.clone(),
        asset: locked.file.clone(),
        url: locked.url.clone(),
        size: locked.size,
        sha256: Some(locked.sha256.clone()),
        checksum_source: Some(github_release_resolver::ChecksumSource::Lock),
    };
    Ok((tag, locked, artifact))
}

/// Locked fetch: zero API calls. Each component's artifact comes from the
/// lock (URL + SHA-256 trust root); the core ensure reuses a complete
/// cache tree or downloads+verifies+extracts. A cached virtio ISO whose
/// hash no longer matches the lock is discarded and refetched
/// (windows-headless `download_if_missing` semantics).
pub async fn fetch_locked(
    client: &GithubClient,
    lock: &Lockfile,
    root: &CacheRoot,
    components: &[Component],
    target: HostTarget,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Vec<ProfileFetch>> {
    let mut out = Vec::new();
    for &component in components {
        let (tag, locked, artifact) = artifact_from_locked(lock, component, target)?;
        let dest = dest_dir(root, component, &tag);
        root.group(component.cache_group())
            .subgroup(&tag)
            .ensure_dir()
            .map_err(|e| Error::io(format!("creating cache group {}: {e}", dest.display())))?;
        if component == Component::VirtioWin {
            let iso = dest.join("virtio-win.iso");
            if iso.is_file() {
                let actual = sha256_file_async(&iso).await?;
                if !actual.eq_ignore_ascii_case(&locked.sha256) {
                    // Stale/corrupt cache: clear so ensure downloads fresh.
                    let _ = tokio::fs::remove_dir_all(&dest).await;
                    root.group(component.cache_group())
                        .subgroup(&tag)
                        .ensure_dir()
                        .map_err(|e| Error::io(format!("recreating cache group: {e}")))?;
                }
            }
        }
        let mut req = EnsureRequest::new(artifact, dest);
        req.expected_sha256 = Some(locked.sha256.clone());
        req.progress = Some(progress);
        let fetched = ensure_cached(client, req).await?;
        out.push(ProfileFetch {
            component: component.as_str().to_string(),
            tag,
            target: target.as_str().to_string(),
            file: fetched.artifact.asset.clone(),
            url: fetched.artifact.url.clone(),
            size: fetched.artifact.size,
            sha256: fetched.sha256.clone(),
            cache_dir: fetched.dest_dir.clone(),
            extracted: fetched.extracted,
            already_cached: fetched.already_cached,
        });
    }
    Ok(out)
}

/// Live fetch for one component+pin (explicit, unfrozen): checksum must
/// come from API digest or a same-release sidecar — this path never
/// trust-on-first-use computes (that is `lock --update`'s job).
pub async fn fetch_live(
    client: &GithubClient,
    root: &CacheRoot,
    component: Component,
    pin: &str,
    target: HostTarget,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<ProfileFetch> {
    let (release, artifact) = resolve_live(client, component, pin, target).await?;
    let Some(sha) = artifact.sha256.clone() else {
        return Err(Error::verification(format!(
            "{} {} has no API digest or checksum sidecar; run `lock --update` to pin a computed hash first",
            component.as_str(),
            release.tag_name
        )));
    };
    let dest = dest_dir(root, component, &release.tag_name);
    root.group(component.cache_group())
        .subgroup(&release.tag_name)
        .ensure_dir()
        .map_err(|e| Error::io(format!("creating cache group {}: {e}", dest.display())))?;
    let mut req = EnsureRequest::new(artifact.clone(), dest);
    req.expected_sha256 = Some(sha);
    req.progress = Some(progress);
    let fetched = ensure_cached(client, req).await?;
    Ok(ProfileFetch {
        component: component.as_str().to_string(),
        tag: release.tag_name.clone(),
        target: target.as_str().to_string(),
        file: fetched.artifact.asset.clone(),
        url: fetched.artifact.url.clone(),
        size: fetched.artifact.size,
        sha256: fetched.sha256.clone(),
        cache_dir: fetched.dest_dir.clone(),
        extracted: fetched.extracted,
        already_cached: fetched.already_cached,
    })
}

// ---------------------------------------------------------------------------
// Lock generation (`lock --update`)
// ---------------------------------------------------------------------------

/// Regenerate lock entries for `updates` (component, optional pin).
/// One release list per component; per-target assets are selected from
/// that same release (exactly-one enforced by the core). Checksums:
/// API digest -> SHA256SUMS/sidecar -> computed while downloading
/// (trust-on-first-use, allowed only here). virtio-win's live sidecar
/// must match the chosen hash. Unmentioned components / the `github`
/// section are preserved from `existing`.
pub async fn update_lock(
    client: &GithubClient,
    existing: Option<Lockfile>,
    updates: &[(Component, Option<String>)],
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Lockfile> {
    let mut lock = existing.unwrap_or_default();
    let repo = release_repo()?;
    for &(component, ref pin) in updates {
        let releases = client.list_releases(&repo).await?;
        let spec = match pin {
            Some(p) => interpret_pin(component, p),
            None => PinSpec::StreamLatest(component.stream_prefix().to_string()),
        };
        let release = github_release_resolver::select_release(&releases, &spec.to_ref())?.clone();
        let target_list: Vec<(String, HostTarget)> = if component == Component::VirtioWin {
            vec![(ANY_TARGET.to_string(), HostTarget::LinuxX86_64)]
        } else {
            component
                .supported_targets()
                .iter()
                .map(|t| (t.as_str().to_string(), *t))
                .collect()
        };
        let mut targets: BTreeMap<String, LockedArtifact> = BTreeMap::new();
        for (key, target) in target_list {
            let selector = selector_for(component, target)?;
            let mut artifact = github_release_resolver::artifact_for(&release, &repo, &selector)?;
            client.fill_checksum(&mut artifact, &release).await;
            if component == Component::VirtioWin {
                if let Some(sha) = &artifact.sha256 {
                    client
                        .verify_sidecar_matches(&release, &artifact.asset, sha)
                        .await?;
                }
            }
            if artifact.sha256.is_none() {
                // Trust-on-first-use: only reachable from this explicit
                // lock/update step. Download once, hash, discard
                // (NamedTempFile deletes on drop, error path included).
                let tmp = tempfile::Builder::new()
                    .prefix("lab-qemu-resolver-lock-")
                    .tempfile()
                    .map_err(|e| Error::io(format!("creating temp file for hashing: {e}")))?;
                let downloaded = client
                    .download_to(&artifact.url, tmp.path(), &mut *progress)
                    .await?;
                drop(tmp);
                if artifact.size > 0 && downloaded.size != artifact.size {
                    return Err(Error::verification(format!(
                        "size mismatch computing checksum for {}: expected {}, got {}",
                        artifact.asset, artifact.size, downloaded.size
                    )));
                }
                artifact.sha256 = Some(downloaded.sha256);
                artifact.checksum_source = Some(github_release_resolver::ChecksumSource::Computed);
            }
            targets.insert(
                key,
                LockedArtifact {
                    file: artifact.asset.clone(),
                    url: artifact.url.clone(),
                    size: artifact.size,
                    sha256: artifact.sha256.clone().unwrap_or_default(),
                },
            );
        }
        lock.components.insert(
            component.as_str().to_string(),
            ComponentLock {
                tag: release.tag_name.clone(),
                targets,
            },
        );
    }
    Ok(lock)
}

// ---------------------------------------------------------------------------
// Verify
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct VerifyCheck {
    pub component: String,
    pub tag: String,
    pub target: String,
    pub file: String,
    /// `ok` | `missing` | `checksum-mismatch` | `not-cached` | `incomplete-lock`
    pub status: String,
    pub required: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreflightCheck {
    pub name: String,
    pub required: String,
    pub host: Option<String>,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyReport {
    pub ok: bool,
    pub target: String,
    pub all_targets: bool,
    pub checks: Vec<VerifyCheck>,
    pub preflight: Vec<PreflightCheck>,
}

/// Verify locked artifacts against the local cache (no download):
/// kept archives are re-hashed; legacy trees are accepted on sentinel
/// presence; virtio ISO files are always re-hashed. With `all_targets`,
/// lock completeness is additionally checked for every published target
/// (non-host cache absence is reported as `not-cached`, not a failure).
pub async fn verify_locked(
    lock: &Lockfile,
    root: &CacheRoot,
    target: HostTarget,
    all_targets: bool,
) -> VerifyReport {
    let mut checks = Vec::new();
    for &component in &Component::all() {
        let Ok(comp_lock) = lock.component(component) else {
            checks.push(VerifyCheck {
                component: component.as_str().into(),
                tag: String::new(),
                target: target.as_str().into(),
                file: String::new(),
                status: "incomplete-lock".into(),
                required: true,
                detail: "component missing from lockfile".into(),
            });
            continue;
        };
        let targets_to_check: Vec<(String, Option<HostTarget>)> =
            if component == Component::VirtioWin {
                vec![(ANY_TARGET.into(), None)]
            } else if all_targets {
                component
                    .supported_targets()
                    .iter()
                    .map(|t| (t.as_str().to_string(), Some(*t)))
                    .collect()
            } else {
                vec![(target.as_str().into(), Some(target))]
            };
        for (key, maybe_target) in targets_to_check {
            let required = maybe_target.is_none() || maybe_target == Some(target);
            let Some(locked) = comp_lock.targets.get(&key) else {
                checks.push(VerifyCheck {
                    component: component.as_str().into(),
                    tag: comp_lock.tag.clone(),
                    target: key.clone(),
                    file: String::new(),
                    status: "incomplete-lock".into(),
                    required: true,
                    detail: format!("no lock entry for target {key}"),
                });
                continue;
            };
            let dest = dest_dir(root, component, &comp_lock.tag);
            let (status, detail) = check_cached_artifact(
                root,
                component,
                &comp_lock.tag,
                &dest,
                locked,
                maybe_target.unwrap_or(target),
            )
            .await;
            checks.push(VerifyCheck {
                component: component.as_str().into(),
                tag: comp_lock.tag.clone(),
                target: key,
                file: locked.file.clone(),
                status: status.into(),
                required,
                detail,
            });
        }
    }
    let preflight = vec![glibc_preflight(target)];
    let ok =
        checks.iter().all(|c| !c.required || c.status == "ok") && preflight.iter().all(|p| p.ok);
    VerifyReport {
        ok,
        target: target.as_str().to_string(),
        all_targets,
        checks,
        preflight,
    }
}

async fn check_cached_artifact(
    root: &CacheRoot,
    component: Component,
    tag: &str,
    dest: &Path,
    locked: &LockedArtifact,
    target: HostTarget,
) -> (&'static str, String) {
    if component == Component::VirtioWin {
        let iso = dest.join("virtio-win.iso");
        if !iso.is_file() {
            return ("missing", format!("{} not cached", iso.display()));
        }
        return match sha256_file_async(&iso).await {
            Ok(actual) if actual.eq_ignore_ascii_case(&locked.sha256) => {
                ("ok", format!("{} sha256 verified", iso.display()))
            }
            Ok(actual) => (
                "checksum-mismatch",
                format!("expected {}, got {actual}", locked.sha256),
            ),
            Err(e) => ("missing", format!("hashing {}: {e}", iso.display())),
        };
    }
    let archive = dest.join(".artifact").join(&locked.file);
    if archive.is_file() {
        return match sha256_file_async(&archive).await {
            Ok(actual) if actual.eq_ignore_ascii_case(&locked.sha256) => {
                ("ok", "archive sha256 verified".to_string())
            }
            Ok(actual) => (
                "checksum-mismatch",
                format!("expected {}, got {actual}", locked.sha256),
            ),
            Err(e) => ("missing", format!("hashing {}: {e}", archive.display())),
        };
    }
    if component_sentinel(root, component, tag, target).is_some() {
        return (
            "ok",
            "extracted tree present (sentinel verified; archive not retained)".into(),
        );
    }
    (
        "not-cached",
        format!("no cached tree at {}", dest.display()),
    )
}

// ---------------------------------------------------------------------------
// glibc preflight (Linux floor from the builder containers: 2.35)
// ---------------------------------------------------------------------------

pub const GLIBC_FLOOR: (u32, u32) = (2, 35);

pub fn parse_ldd_version(text: &str) -> Option<(u32, u32)> {
    // `ldd (Ubuntu GLIBC 2.35-0ubuntu3) 2.35` — take the first `N.M`
    // following a `GLIBC`-ish token when present, else the first N.M.
    let mut first: Option<String> = None;
    for token in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        if token.is_empty() || token == "." {
            continue;
        }
        first = Some(token.to_string());
        break;
    }
    let v = first?;
    let mut it = v.split('.');
    let major: u32 = it.next()?.parse().ok()?;
    let minor: u32 = it.next()?.parse().ok()?;
    Some((major, minor))
}

pub fn glibc_preflight(target: HostTarget) -> PreflightCheck {
    let required = format!(">= {}.{}", GLIBC_FLOOR.0, GLIBC_FLOOR.1);
    if !target.is_linux() || !cfg!(target_os = "linux") {
        return PreflightCheck {
            name: "glibc-baseline".into(),
            required,
            host: None,
            ok: true,
            detail: "not applicable (Linux target on a non-Linux check)".into(),
        };
    }
    let host_version = std::process::Command::new("ldd")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| {
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            parse_ldd_version(&text)
        });
    match host_version {
        Some((maj, min)) if (maj, min) >= GLIBC_FLOOR => PreflightCheck {
            name: "glibc-baseline".into(),
            host: Some(format!("{maj}.{min}")),
            required,
            ok: true,
            detail: format!(
                "host glibc {maj}.{min} meets the {} portable floor",
                GLIBC_FLOOR.0
            ),
        },
        Some((maj, min)) => PreflightCheck {
            name: "glibc-baseline".into(),
            host: Some(format!("{maj}.{min}")),
            required,
            ok: false,
            detail: format!(
                "host glibc {maj}.{min} is below the {}.{} floor the Linux portable builds require",
                GLIBC_FLOOR.0, GLIBC_FLOOR.1
            ),
        },
        None => PreflightCheck {
            name: "glibc-baseline".into(),
            host: None,
            required,
            ok: false,
            detail: "could not determine host glibc (`ldd --version` unavailable or unparsable)"
                .into(),
        },
    }
}

// ---------------------------------------------------------------------------
// Generic `gh` passthrough
// ---------------------------------------------------------------------------

/// Parse `owner/repo@<ref>`.
pub fn parse_gh_spec(spec: &str) -> Result<(Repo, String)> {
    let (repo_part, ref_part) = spec.split_once('@').ok_or_else(|| {
        Error::resolution(format!(
            "expected owner/repo@<ref>, got {spec:?} (e.g. PowerShell/Win32-OpenSSH@10.0.0.0p2-Preview)"
        ))
    })?;
    if ref_part.is_empty() {
        return Err(Error::resolution(format!("empty ref in {spec:?}")));
    }
    Ok((Repo::parse(repo_part)?, ref_part.to_string()))
}

/// Ref for a bare `gh` ref string: `latest`, else exact tag when it
/// exists in the list, else series prefix.
pub async fn gh_resolve_ref(client: &GithubClient, repo: &Repo, ref_str: &str) -> Result<Ref> {
    if ref_str == "latest" {
        return Ok(Ref::Latest);
    }
    let releases = client.list_releases(repo).await?;
    if releases.iter().any(|r| !r.draft && r.tag_name == ref_str) {
        Ok(Ref::Exact(ref_str.to_string()))
    } else {
        Ok(Ref::LatestByPrefix(ref_str.to_string()))
    }
}

pub struct GhResolved {
    pub release: github_release_resolver::Release,
    pub artifact: Artifact,
}

/// Live `gh resolve` (fills checksum from digest/sidecar like the core).
pub async fn gh_resolve(
    client: &GithubClient,
    repo: &Repo,
    ref_str: &str,
    selector: &AssetSelector,
) -> Result<GhResolved> {
    let rref = gh_resolve_ref(client, repo, ref_str).await?;
    let (release, artifact) = client.resolve_release(repo, &rref, selector).await?;
    Ok(GhResolved { release, artifact })
}

/// Locked `gh` artifact from the lockfile's `github` section (exact tag
/// refs only), or a resolution error when absent.
pub fn gh_locked_artifact(
    lock: &Lockfile,
    repo: &Repo,
    tag: &str,
    asset: &str,
) -> Result<Artifact> {
    let entry: &GithubEntry = lock
        .github_entry(&repo.full_name(), tag, asset)
        .ok_or_else(|| {
            Error::resolution(format!(
                "lockfile has no github entry for {}@{tag}/{asset} (fail closed; fetch unlocked or record it first)",
                repo.full_name()
            ))
        })?;
    Ok(Artifact {
        repo: entry.repo.clone(),
        tag: entry.tag.clone(),
        asset: entry.asset.clone(),
        url: entry.url.clone(),
        size: entry.size,
        sha256: Some(entry.sha256.clone()),
        checksum_source: Some(github_release_resolver::ChecksumSource::Lock),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_interpretation() {
        assert_eq!(
            interpret_pin(Component::Qemu, "latest"),
            PinSpec::StreamLatest("qemu-v".into())
        );
        assert_eq!(
            interpret_pin(Component::Qemu, "qemu-v11.1.4"),
            PinSpec::Series("qemu-v11.1.4".into())
        );
        assert_eq!(
            interpret_pin(Component::Qemu, "qemu-v11.1.4-77"),
            PinSpec::Exact("qemu-v11.1.4-77".into())
        );
        assert_eq!(
            interpret_pin(Component::Wimlib, "wimlib-v1.14.5-50"),
            PinSpec::Exact("wimlib-v1.14.5-50".into())
        );
        assert_eq!(
            interpret_pin(Component::VirtioWin, "drivers-20261221"),
            PinSpec::Exact("drivers-20261221".into())
        );
        assert_eq!(
            interpret_pin(Component::Qemu, "series:qemu-v11.1"),
            PinSpec::Series("qemu-v11.1".into())
        );
        assert_eq!(
            interpret_pin(Component::Qemu, "exact:qemu-v11.1.4"),
            PinSpec::Exact("qemu-v11.1.4".into())
        );
    }

    #[test]
    fn glibc_ldd_parsing() {
        assert_eq!(
            parse_ldd_version("ldd (Ubuntu GLIBC 2.35-0ubuntu3.8) 2.35\n"),
            Some((2, 35))
        );
        assert_eq!(
            parse_ldd_version("ldd (Debian GLIBC 2.36-9+deb12u13) 2.36"),
            Some((2, 36))
        );
        assert_eq!(parse_ldd_version("no numbers here"), None);
        assert!(glibc_preflight(HostTarget::MacosArm64).ok);
    }

    #[test]
    fn gh_spec_parsing() {
        let (repo, r) = parse_gh_spec("PowerShell/Win32-OpenSSH@10.0.0.0p2-Preview").unwrap();
        assert_eq!(repo.full_name(), "PowerShell/Win32-OpenSSH");
        assert_eq!(r, "10.0.0.0p2-Preview");
        assert!(parse_gh_spec("no-at-sign").is_err());
        assert!(parse_gh_spec("owner/repo@").is_err());
    }
}

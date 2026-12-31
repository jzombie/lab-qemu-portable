//! Profile operations: pin interpretation, live resolution, lock
//! generation, locked/live fetch, cached-tree location (`paths`), and
//! verification. All of it sits on the generic core
//! (`github-release-resolver`) + cache-manager groups.

use crate::lockfile::{component_tag, locked_entry, prune_component};
use crate::targets::{asset_pattern, Component, HostTarget, RELEASE_REPO};
use cache_manager::CacheRoot;
use github_release_resolver::{
    ensure_cached, sha256_file_async, Artifact, AssetSelector, EnsureRequest, Error, GithubClient,
    LockEntry, Lockfile, Ref, Release, Repo, Result,
};
use serde::Serialize;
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

pub(crate) fn selector_for(component: Component, target: HostTarget) -> Result<AssetSelector> {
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

/// List this repo's releases live (one API listing, no download),
/// optionally narrowed to one component's tag stream, newest first.
pub async fn list_live_releases(
    client: &GithubClient,
    component: Option<Component>,
) -> Result<Vec<Release>> {
    let releases = client.list_releases(&release_repo()?).await?;
    Ok(filter_releases(releases, component))
}

/// Filter a fetched release list to one component's stream (`None` =
/// every stream) and sort newest first (published, then created, then
/// tag). Pure, so the CLI's `list` ordering is unit-testable offline.
/// Drafts/prereleases are kept (callers mark them); resolution paths
/// still exclude them as before.
pub fn filter_releases(mut releases: Vec<Release>, component: Option<Component>) -> Vec<Release> {
    if let Some(component) = component {
        releases.retain(|r| r.tag_name.starts_with(component.stream_prefix()));
    }
    releases.sort_by(|a, b| {
        (
            b.published_at.as_deref().unwrap_or(""),
            b.created_at.as_deref().unwrap_or(""),
            b.tag_name.as_str(),
        )
            .cmp(&(
                a.published_at.as_deref().unwrap_or(""),
                a.created_at.as_deref().unwrap_or(""),
                a.tag_name.as_str(),
            ))
    });
    releases
}

// ---------------------------------------------------------------------------
// Cache layout + binary location (`paths`)
// ---------------------------------------------------------------------------

/// Encode an arbitrary string (tag, asset, owner…) into ONE safe
/// directory component: percent-encode `%`, `/`, `\`, `:`, control
/// chars, and whole-string `.`/`..`. Ordinary tags/assets pass
/// through unchanged (`qemu-v11.1.4-77`); third-party slash tags
/// (`cli/v1.0.0` → `cli%2Fv1.0.0`) stay usable single dirs and can
/// never escape their cache group via `..` segments. Deterministic,
/// so lock-based lookup and directory scan agree on the name.
fn safe_component(raw: &str) -> String {
    if raw.is_empty() {
        return "%".to_string();
    }
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '%' => out.push_str("%25"),
            '/' => out.push_str("%2F"),
            '\\' => out.push_str("%5C"),
            ':' => out.push_str("%3A"),
            c if c.is_control() => out.push_str(&format!("%{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    if out == "." || out == ".." {
        return out.replace('.', "%2E");
    }
    // Windows silently strips trailing dots/spaces and refuses or
    // aliases reserved device stems (CON, NUL.tar.gz, …): encode those
    // so the component round-trips verbatim on every filesystem.
    let mut end = out.len();
    while end > 0 && matches!(out.as_bytes()[end - 1], b'.' | b' ') {
        end -= 1;
    }
    let mut out = if end < out.len() {
        let mut encoded = String::with_capacity(out.len() + 4 * (out.len() - end));
        encoded.push_str(&out[..end]);
        for c in out[end..].chars() {
            encoded.push_str(match c {
                '.' => "%2E",
                ' ' => "%20",
                _ => unreachable!("trailing scan only matches '.'/' '"),
            });
        }
        encoded
    } else {
        out
    };
    if github_release_resolver::is_windows_reserved_component(&out) {
        // Percent-encode the first letter (`nul` -> `%6Eul`): the stem
        // no longer matches a device name on any filesystem.
        let first = out.chars().next().unwrap();
        out = format!("%{:02X}{}", first as u32, &out[first.len_utf8()..]);
    }
    out
}

/// Extracted-tree dir for one component tag (+target for the
/// target-specific components): `<root>/<group>/<tag>/<target>`
/// (e.g. `<root>/qemu-portable/qemu-v11.1.4-77/linux-x86_64/`).
/// virtio-win is target-independent: `<root>/virtio-win/<tag>/`.
/// Scoping by target keeps multi-target caches from wiping each
/// other when an incomplete dest is replaced.
pub fn dest_dir(root: &CacheRoot, component: Component, tag: &str, target: HostTarget) -> PathBuf {
    let g = root
        .group(component.cache_group())
        .subgroup(safe_component(tag));
    match component {
        Component::VirtioWin => g.path().to_path_buf(),
        _ => g.subgroup(target.as_str()).path().to_path_buf(),
    }
}

/// Generic-passthrough cache dir, scoped by repo, tag AND asset:
/// `<root>/gh/<owner>/<repo>/<tag>/<asset>/`. Separate owner/name
/// subgroups avoid `a/b-c` vs `a-b/c` collisions; the asset scope
/// keeps two assets of one release from wiping each other.
pub fn gh_dest_dir(root: &CacheRoot, repo: &Repo, tag: &str, asset: &str) -> PathBuf {
    root.group("gh")
        .subgroup(safe_component(&repo.owner))
        .subgroup(safe_component(&repo.name))
        .subgroup(safe_component(tag))
        .subgroup(safe_component(asset))
        .path()
        .to_path_buf()
}

fn candidate_dests(
    root: &CacheRoot,
    component: Component,
    target: HostTarget,
    lock: Option<&Lockfile>,
) -> Vec<PathBuf> {
    if let Some(lock) = lock {
        if let Ok(tag) = component_tag(lock, component) {
            return vec![dest_dir(root, component, &tag, target)];
        }
    }
    // No lock: every cached tag dir (newest tag name first); for
    // target-specific components descend into the target subdir.
    let group = root.group(component.cache_group()).path().to_path_buf();
    let mut tag_dirs: Vec<PathBuf> = std::fs::read_dir(&group)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    tag_dirs.sort_by(|a, b| b.cmp(a));
    match component {
        Component::VirtioWin => tag_dirs,
        _ => tag_dirs
            .into_iter()
            .map(|tag_dir| tag_dir.join(target.as_str()))
            .filter(|p| p.is_dir())
            .collect(),
    }
}

fn find_named(dest: &Path, filename: &str, inner_dir: &str) -> Option<PathBuf> {
    // Established archive layouts only:
    //   <dest>/<inner>/bin/<name>   (linux/macos archives: qemu-portable/bin/…)
    //   <dest>/bin/<name>
    //   <dest>/<inner>/<name>       (windows archives: exes at inner top level)
    //   <dest>/<name>
    let candidates = [
        dest.join(inner_dir).join("bin").join(filename),
        dest.join("bin").join(filename),
        dest.join(inner_dir).join(filename),
        dest.join(filename),
    ];
    candidates.iter().find(|c| c.is_file()).cloned()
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
/// per-component tag dirs are consulted; without one, every cached tag
/// dir under each component group is scanned (newest tag name first).
/// Only the versioned cache layout is recognized.
pub fn locate_paths(root: &CacheRoot, target: HostTarget, lock: Option<&Lockfile>) -> LocatedPaths {
    let mut out = LocatedPaths::default();
    for dest in candidate_dests(root, Component::Qemu, target, lock) {
        let one = locate_in_dest(&dest, Component::Qemu, target);
        if out.qemu_system.is_none() {
            out.qemu_system = one.qemu_system;
        }
        if out.qemu_img.is_none() {
            out.qemu_img = one.qemu_img;
        }
        if out.qemu_system.is_some() && out.qemu_img.is_some() {
            break;
        }
    }
    for dest in candidate_dests(root, Component::Wimlib, target, lock) {
        out.wimlib_imagex = locate_in_dest(&dest, Component::Wimlib, target).wimlib_imagex;
        if out.wimlib_imagex.is_some() {
            break;
        }
    }
    // virtio-win.iso: versioned cache dirs only, file at the dest root.
    for dest in candidate_dests(root, Component::VirtioWin, target, lock) {
        out.virtio_iso = locate_in_dest(&dest, Component::VirtioWin, target).virtio_iso;
        if out.virtio_iso.is_some() {
            break;
        }
    }
    out
}

/// Locate one component's binaries inside ONE already-known cache
/// dest dir (e.g. the `cache_dir` a fetch just installed to, which
/// may not be the lockfile's tag dir). Unset fields = not found there.
pub fn locate_in_dest(dest: &Path, component: Component, target: HostTarget) -> LocatedPaths {
    let mut out = LocatedPaths::default();
    match component {
        Component::Qemu => {
            out.qemu_system = find_named(dest, &target.qemu_system_name(), "qemu-portable");
            out.qemu_img = find_named(dest, &target.qemu_img_name(), "qemu-portable");
        }
        Component::Wimlib => {
            out.wimlib_imagex = find_named(dest, &target.wimlib_imagex_name(), "wimlib-portable");
        }
        Component::VirtioWin => {
            let iso = dest.join("virtio-win.iso");
            if iso.is_file() {
                out.virtio_iso = Some(iso);
            }
        }
    }
    out
}

/// Relative candidate paths (same layouts as `find_named`) for the
/// files a complete cache tree for `component`+`target` must
/// contain — handed to the core as `EnsureRequest::required_files`
/// so a tree with deleted binaries is incomplete and self-heals.
fn required_files_for(component: Component, target: HostTarget) -> Vec<Vec<PathBuf>> {
    fn rel_candidates(filename: &str, inner_dir: &str) -> Vec<PathBuf> {
        let inner = PathBuf::from(inner_dir);
        vec![
            inner.join("bin").join(filename),
            PathBuf::from("bin").join(filename),
            inner.join(filename),
            PathBuf::from(filename),
        ]
    }
    match component {
        Component::Qemu => vec![
            rel_candidates(&target.qemu_system_name(), "qemu-portable"),
            rel_candidates(&target.qemu_img_name(), "qemu-portable"),
        ],
        Component::Wimlib => vec![rel_candidates(
            &target.wimlib_imagex_name(),
            "wimlib-portable",
        )],
        Component::VirtioWin => vec![vec![PathBuf::from("virtio-win.iso")]],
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
) -> Result<(String, LockEntry, Artifact)> {
    let entry = locked_entry(lock, component, target)?;
    let artifact = entry.artifact();
    Ok((entry.tag.clone(), entry, artifact))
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
        let dest = dest_dir(root, component, &tag, target);
        // NOTE: do not pre-create the leaf dest dir here — ensure_cached
        // installs by renaming its staging tree onto dest, which fails
        // on Windows when dest already exists. It creates the parent
        // itself; the cache-manager group dirs are part of that path.
        // No caller-side virtio hash/wipe: ensure_cached re-verifies the
        // cached ISO under its per-dest install lock in a single pass
        // and self-heals a corrupt cache by refetching.
        let mut req = EnsureRequest::new(artifact, dest);
        req.expected_sha256 = Some(locked.sha256.clone());
        req.required_files = required_files_for(component, target);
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
    let dest = dest_dir(root, component, &release.tag_name, target);
    // No leaf ensure_dir: ensure_cached creates the parent and installs
    // via rename onto dest (pre-creating dest breaks Windows cold cache).
    let mut req = EnsureRequest::new(artifact.clone(), dest);
    req.expected_sha256 = Some(sha);
    req.required_files = required_files_for(component, target);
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
/// must match the chosen hash. Unmentioned components and generic
/// sideload entries are preserved from `existing`.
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
        let target_list: Vec<HostTarget> = if component == Component::VirtioWin {
            vec![HostTarget::LinuxX86_64]
        } else {
            component.supported_targets().to_vec()
        };
        let mut fresh: Vec<LockEntry> = Vec::new();
        for target in target_list {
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
            fresh.push(LockEntry {
                repo: RELEASE_REPO.to_string(),
                tag: release.tag_name.clone(),
                asset: artifact.asset.clone(),
                url: artifact.url.clone(),
                size: artifact.size,
                sha256: artifact.sha256.clone().unwrap_or_default(),
            });
        }
        // Replace this component's stream entries wholesale (exactly
        // one tag per component); other components and sideloads stay.
        prune_component(&mut lock, component);
        for entry in fresh {
            lock.put(entry);
        }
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
/// kept archives are re-hashed and must match the lock; virtio ISO
/// files are always re-hashed. With `all_targets`,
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
        // Missing or multi-tag stream: one incomplete-lock check for
        // the component, carrying the real error — never a bogus
        // empty-tag dest lookup.
        let tag = match component_tag(lock, component) {
            Ok(tag) => tag,
            Err(e) => {
                checks.push(VerifyCheck {
                    component: component.as_str().into(),
                    tag: String::new(),
                    target: target.as_str().into(),
                    file: String::new(),
                    status: "incomplete-lock".into(),
                    required: true,
                    detail: e.to_string(),
                });
                continue;
            }
        };
        let targets_to_check: Vec<(String, Option<HostTarget>)> =
            if component == Component::VirtioWin {
                vec![("any".into(), None)]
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
            let locked = match locked_entry(lock, component, maybe_target.unwrap_or(target)) {
                Ok(e) => e,
                Err(e) => {
                    checks.push(VerifyCheck {
                        component: component.as_str().into(),
                        tag: tag.clone(),
                        target: key.clone(),
                        file: String::new(),
                        status: "incomplete-lock".into(),
                        required: true,
                        detail: e.to_string(),
                    });
                    continue;
                }
            };
            let dest = dest_dir(root, component, &tag, maybe_target.unwrap_or(target));
            let (status, detail) =
                check_cached_artifact(component, maybe_target.unwrap_or(target), &dest, &locked)
                    .await;
            checks.push(VerifyCheck {
                component: component.as_str().into(),
                tag: tag.clone(),
                target: key,
                file: locked.asset.clone(),
                status: status.into(),
                required,
                detail,
            });
        }
    }
    let preflight = vec![glibc_preflight(target)];
    // A PRESENT non-host cache that fails verification (corrupt archive,
    // missing binaries) must fail the report; only genuine absence
    // (`not-cached`) is tolerated for non-required checks.
    let ok = checks
        .iter()
        .all(|c| c.status == "ok" || (!c.required && c.status == "not-cached"))
        && preflight.iter().all(|p| p.ok);
    VerifyReport {
        ok,
        target: target.as_str().to_string(),
        all_targets,
        checks,
        preflight,
    }
}

/// Verify one cached dest dir against an expected file+SHA-256:
/// the kept archive (or virtio ISO) must hash-match, the provenance
/// marker must match, and the component's extracted binaries for
/// `target` must be present. Deleting binaries or the marker fails
/// verify even when the kept archive is intact.
pub async fn verify_cached_artifact_at(
    dest: &Path,
    component: Component,
    target: HostTarget,
    file: &str,
    sha256: &str,
) -> (&'static str, String) {
    let locked = LockEntry {
        repo: RELEASE_REPO.to_string(),
        tag: String::new(),
        asset: file.to_string(),
        url: String::new(),
        size: 0,
        sha256: sha256.to_string(),
    };
    check_cached_artifact(component, target, dest, &locked).await
}

async fn check_cached_artifact(
    component: Component,
    target: HostTarget,
    dest: &Path,
    locked: &LockEntry,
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
    let archive = dest.join(".artifact").join(&locked.asset);
    if archive.is_file() {
        return match sha256_file_async(&archive).await {
            Ok(actual) if actual.eq_ignore_ascii_case(&locked.sha256) => {
                if !github_release_resolver::marker_matches(dest, Some(&locked.sha256)) {
                    return (
                        "missing",
                        format!(
                            "provenance marker missing or mismatched at {}",
                            dest.join(github_release_resolver::MARKER_FILE).display()
                        ),
                    );
                }
                let located = locate_in_dest(dest, component, target);
                let missing: Vec<&str> = match component {
                    Component::Qemu => [
                        ("qemu_system", located.qemu_system.is_none()),
                        ("qemu_img", located.qemu_img.is_none()),
                    ]
                    .into_iter()
                    .filter(|(_, is_none)| *is_none)
                    .map(|(name, _)| name)
                    .collect(),
                    Component::Wimlib => {
                        if located.wimlib_imagex.is_none() {
                            vec!["wimlib_imagex"]
                        } else {
                            Vec::new()
                        }
                    }
                    Component::VirtioWin => Vec::new(),
                };
                if missing.is_empty() {
                    ("ok", "archive sha256 verified".to_string())
                } else {
                    (
                        "missing",
                        format!(
                            "extracted binaries missing ({}) under {}",
                            missing.join(", "),
                            dest.display()
                        ),
                    )
                }
            }
            Ok(actual) => (
                "checksum-mismatch",
                format!("expected {}, got {actual}", locked.sha256),
            ),
            Err(e) => ("missing", format!("hashing {}: {e}", archive.display())),
        };
    }
    (
        "not-cached",
        format!("no verified cached archive at {}", dest.display()),
    )
}

// ---------------------------------------------------------------------------
// glibc preflight (Linux floor from the builder containers: 2.35)
// ---------------------------------------------------------------------------

pub const GLIBC_FLOOR: (u32, u32) = (2, 35);

pub fn parse_ldd_version(text: &str) -> Option<(u32, u32)> {
    // `ldd (Ubuntu GLIBC 2.35-0ubuntu3.8) 2.35`: the authoritative
    // version is the trailing token AFTER the parenthesized vendor
    // banner on line 1. Numbers inside the banner (Buildroot release
    // years, distro suffixes like `Vendor8`) are not the glibc version
    // and previously caused both false passes and false failures.
    let line = text.lines().next()?;
    let tail = line.rsplit_once(')').map(|(_, rest)| rest).unwrap_or(line);
    let token = tail.split_whitespace().last()?;
    let mut it = token.split('.');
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
                "host glibc {maj}.{min} meets the {}.{} portable floor",
                GLIBC_FLOOR.0, GLIBC_FLOOR.1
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

/// Ref for a bare `gh` ref string given an already-fetched release
/// list: `latest`, else exact tag when it exists in the list, else
/// series prefix.
fn gh_ref_from_releases(releases: &[Release], ref_str: &str) -> Ref {
    if ref_str == "latest" {
        return Ref::Latest;
    }
    if releases.iter().any(|r| !r.draft && r.tag_name == ref_str) {
        Ref::Exact(ref_str.to_string())
    } else {
        Ref::LatestByPrefix(ref_str.to_string())
    }
}

/// Ref for a bare `gh` ref string: `latest`, else exact tag when it
/// exists in the list, else series prefix.
pub async fn gh_resolve_ref(client: &GithubClient, repo: &Repo, ref_str: &str) -> Result<Ref> {
    if ref_str == "latest" {
        return Ok(Ref::Latest);
    }
    let releases = client.list_releases(repo).await?;
    Ok(gh_ref_from_releases(&releases, ref_str))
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
    let releases = client.list_releases(repo).await?;
    let rref = gh_ref_from_releases(&releases, ref_str);
    let (release, artifact) = client
        .resolve_from(&releases, repo, &rref, selector)
        .await?;
    Ok(GhResolved { release, artifact })
}

/// Locked `gh` artifact from the lockfile's generic entries (exact
/// tag refs only), or a resolution error when absent.
pub fn gh_locked_artifact(
    lock: &Lockfile,
    repo: &Repo,
    tag: &str,
    asset: &str,
) -> Result<Artifact> {
    let entry = lock
        .get(&repo.full_name(), tag, asset)
        .ok_or_else(|| {
            Error::resolution(format!(
                "lockfile has no entry for {}@{tag}/{asset} (fail closed; fetch unlocked or record it first)",
                repo.full_name()
            ))
        })?;
    Ok(entry.artifact())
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
    fn filter_releases_by_stream_newest_first() {
        fn rel(tag: &str, published: &str) -> Release {
            Release {
                tag_name: tag.to_string(),
                name: None,
                draft: false,
                prerelease: false,
                published_at: Some(published.to_string()),
                created_at: None,
                assets: vec![],
            }
        }
        let releases = vec![
            rel("qemu-v11.1.3", "2026-01-01T00:00:00Z"),
            rel("drivers-20261228", "2026-03-01T00:00:00Z"),
            rel("qemu-v11.1.4-77", "2026-02-01T00:00:00Z"),
            rel("unrelated-v1", "2026-04-01T00:00:00Z"),
        ];
        let qemu = filter_releases(releases.clone(), Some(Component::Qemu));
        assert_eq!(
            qemu.iter().map(|r| r.tag_name.as_str()).collect::<Vec<_>>(),
            ["qemu-v11.1.4-77", "qemu-v11.1.3"]
        );
        let all = filter_releases(releases, None);
        assert_eq!(all[0].tag_name, "unrelated-v1", "newest first, unfiltered");
        assert_eq!(all.len(), 4);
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
        // Vendor-banner regression: banner numbers are not the version.
        // Buildroot year must not false-pass an old (2.31) glibc…
        assert_eq!(
            parse_ldd_version("ldd (Buildroot 2024.02) 2.31"),
            Some((2, 31))
        );
        assert!((2, 31) < GLIBC_FLOOR);
        // …and a banner digit must not false-fail a valid (2.38) host.
        assert_eq!(
            parse_ldd_version("ldd (Vendor8 GLIBC 2.38) 2.38"),
            Some((2, 38))
        );
        assert_eq!(parse_ldd_version("no numbers here"), None);
        assert!(glibc_preflight(HostTarget::MacosArm64).ok);
    }

    #[test]
    fn dest_dirs_scope_target_and_asset() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::cache_root_at(dir.path());
        // Per-target scope: two targets of one tag never share a dest.
        let linux = dest_dir(
            &root,
            Component::Qemu,
            "qemu-v11.1.4-77",
            HostTarget::LinuxX86_64,
        );
        let win = dest_dir(
            &root,
            Component::Qemu,
            "qemu-v11.1.4-77",
            HostTarget::WindowsX86_64,
        );
        assert_ne!(linux, win);
        assert!(linux.ends_with("qemu-v11.1.4-77/linux-x86_64"));
        // virtio-win stays target-independent.
        assert!(dest_dir(
            &root,
            Component::VirtioWin,
            "drivers-20261221",
            HostTarget::LinuxX86_64
        )
        .ends_with("virtio-win/drivers-20261221"));
        // gh scope: owner and repo are separate components (no
        // a/b-c vs a-b/c collision) and the asset scopes the leaf.
        let repo = Repo::parse("foo/bar-baz").unwrap();
        let other = Repo::parse("foo-bar/baz").unwrap();
        let a = gh_dest_dir(&root, &repo, "v1", "a.zip");
        assert_ne!(a, gh_dest_dir(&root, &other, "v1", "a.zip"));
        assert_ne!(a, gh_dest_dir(&root, &repo, "v1", "b.zip"));
        assert!(a.ends_with("gh/foo/bar-baz/v1/a.zip"));
        // Slash tags encode into one component instead of escaping.
        let slash = gh_dest_dir(&root, &repo, "cli/v1.0.0", "a.zip");
        assert!(slash.ends_with("gh/foo/bar-baz/cli%2Fv1.0.0/a.zip"));
        assert!(slash.starts_with(root.path()));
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

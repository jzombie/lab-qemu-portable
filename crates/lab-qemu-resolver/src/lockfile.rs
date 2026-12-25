//! Profile layer over the generic lockfile (`github-release-resolver`).
//!
//! The lockfile format, parsing, validation, and atomic save live in
//! the generic core ([`github_release_resolver::Lockfile`]: entries
//! keyed `owner/repo@tag/asset`). This module is only the lab-qemu
//! semantics on top: which entries belong to which component stream,
//! and the exactly-one lookup per component+target. One lockfile in
//! the cache root (`lab-qemu.lock.json`) holds the profile pins plus
//! any generic `gh` sideloads, all as indistinguishable generic
//! entries; the profile derives its tested combination from the
//! stream prefixes (`qemu-v*`, `wimlib-v*`, `drivers-*`).

use crate::profile::selector_for;
use crate::targets::{Component, HostTarget, RELEASE_REPO};
use github_release_resolver::{AssetSelector, Error, LockEntry, Lockfile, Result};
use std::collections::BTreeSet;

/// Cache-root lockfile name (one shared file: profile pins + sideloads).
pub const LOCKFILE_NAME: &str = "lab-qemu.lock.json";

/// Asset selectors for every target a component publishes (virtio-win
/// publishes one target-independent ISO).
fn component_selectors(component: Component) -> Vec<AssetSelector> {
    let targets: Vec<HostTarget> = if component == Component::VirtioWin {
        vec![HostTarget::LinuxX86_64]
    } else {
        component.supported_targets().to_vec()
    };
    targets
        .iter()
        .filter_map(|t| selector_for(component, *t).ok())
        .collect()
}

/// The component's exact tag, derived from its entries: precisely one
/// stream tag may be present (the tested combination). Zero matches
/// or a second tag both fail closed.
pub fn component_tag(lock: &Lockfile, component: Component) -> Result<String> {
    let selectors = component_selectors(component);
    let prefix = component.stream_prefix();
    let mut tags: BTreeSet<&str> = BTreeSet::new();
    for e in lock.entries.values() {
        if e.repo == RELEASE_REPO
            && e.tag.starts_with(prefix)
            && selectors.iter().any(|s| s.matches(&e.asset))
        {
            tags.insert(e.tag.as_str());
        }
    }
    match tags.len() {
        1 => Ok(tags.into_iter().next().unwrap().to_string()),
        0 => Err(Error::resolution(format!(
            "lockfile has no {} component (regenerate with `lock --update`)",
            component.as_str()
        ))),
        _ => Err(Error::resolution(format!(
            "lockfile {} entries span multiple tags ({}) (fail closed; regenerate with `lock --update`)",
            component.as_str(),
            tags.into_iter().collect::<Vec<_>>().join(", ")
        ))),
    }
}

/// Locked entry for one component+target: the unique generic entry in
/// this repo at the component's single stream tag (see
/// [`component_tag`]) whose asset matches the target's selector.
/// virtio-win.iso is target-independent. A stream spanning multiple
/// tags, zero matches, or ambiguous matches all fail closed — one
/// lockfile is one tested combination per component.
pub fn locked_entry(
    lock: &Lockfile,
    component: Component,
    target: HostTarget,
) -> Result<LockEntry> {
    let tag = component_tag(lock, component)?;
    let selector = selector_for(component, target)?;
    let hits: Vec<&LockEntry> = lock
        .entries
        .values()
        .filter(|e| e.repo == RELEASE_REPO && e.tag == tag && selector.matches(&e.asset))
        .collect();
    match hits.len() {
        1 => Ok(hits[0].clone()),
        0 => Err(Error::resolution(format!(
            "lockfile has no entry for {} {} (fail closed; regenerate with `lock --update`)",
            component.as_str(),
            target.as_str()
        ))),
        _ => Err(Error::resolution(format!(
            "lockfile {} {} entries are ambiguous ({} matches; fail closed; regenerate with `lock --update`)",
            component.as_str(),
            target.as_str(),
            hits.len()
        ))),
    }
}

/// Drop every entry in this component's stream (done before inserting
/// a refreshed component in `lock --update`, so exactly one tag per
/// component is ever present). Other components and generic sideloads
/// are untouched.
pub fn prune_component(lock: &mut Lockfile, component: Component) {
    let prefix = component.stream_prefix();
    let keys: Vec<String> = lock
        .entries
        .iter()
        .filter(|(_, e)| e.repo == RELEASE_REPO && e.tag.starts_with(prefix))
        .map(|(k, _)| k.clone())
        .collect();
    for key in keys {
        lock.entries.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(tag: &str, asset: &str, sha: char) -> LockEntry {
        LockEntry {
            repo: RELEASE_REPO.into(),
            tag: tag.into(),
            asset: asset.into(),
            url: format!("https://example.invalid/{asset}"),
            size: 10,
            sha256: sha.to_string().repeat(64),
        }
    }

    fn sample() -> Lockfile {
        let mut lock = Lockfile::new();
        lock.put(entry(
            "qemu-v11.1.4-77",
            "qemu-portable-linux-x86_64-11.1.4.tar.xz",
            'a',
        ));
        lock.put(entry(
            "qemu-v11.1.4-77",
            "qemu-portable-macos-arm64-11.1.4.tar.gz",
            'b',
        ));
        lock.put(entry("drivers-20261221", "virtio-win.iso", 'c'));
        lock.put(LockEntry {
            repo: "PowerShell/Win32-OpenSSH".into(),
            tag: "10.0.0.0p2-Preview".into(),
            asset: "OpenSSH-Win64.zip".into(),
            url: "https://example.invalid/OpenSSH-Win64.zip".into(),
            size: 1,
            sha256: "d".repeat(64),
        });
        lock
    }

    #[test]
    fn locked_entry_derives_component_and_target() {
        let lock = sample();
        let e = locked_entry(&lock, Component::Qemu, HostTarget::LinuxX86_64).unwrap();
        assert_eq!(e.tag, "qemu-v11.1.4-77");
        assert_eq!(component_tag(&lock, Component::Qemu).unwrap(), e.tag);
        // virtio lookup ignores the concrete target.
        let v = locked_entry(&lock, Component::VirtioWin, HostTarget::WindowsX86_64).unwrap();
        assert_eq!(v.asset, "virtio-win.iso");
        // Missing target fails closed (resolution), it does not guess.
        let err = locked_entry(&lock, Component::Qemu, HostTarget::WindowsX86_64).unwrap_err();
        assert_eq!(err.kind(), github_release_resolver::ErrorKind::Resolution);
        // Missing component fails closed too.
        assert!(component_tag(&lock, Component::Wimlib).is_err());
    }

    #[test]
    fn locked_entry_rejects_ambiguity_and_prune_is_stream_scoped() {
        // Disjoint tags per target (split-version stream) also fail
        // closed: the single-tag invariant is enforced before lookup.
        let mut split = sample();
        split.entries.remove(&Lockfile::entry_key(
            RELEASE_REPO,
            "qemu-v11.1.4-77",
            "qemu-portable-macos-arm64-11.1.4.tar.gz",
        ));
        split.put(entry(
            "qemu-v11.1.5-1",
            "qemu-portable-macos-arm64-11.1.5.tar.gz",
            'e',
        ));
        assert!(locked_entry(&split, Component::Qemu, HostTarget::LinuxX86_64).is_err());
        let mut lock = sample();
        // A second qemu tag for the same target makes lookup ambiguous.
        lock.put(entry(
            "qemu-v11.1.5-1",
            "qemu-portable-linux-x86_64-11.1.5.tar.xz",
            'e',
        ));
        assert!(locked_entry(&lock, Component::Qemu, HostTarget::LinuxX86_64).is_err());
        assert!(component_tag(&lock, Component::Qemu).is_err());
        // Pruning qemu removes only qemu-stream entries.
        prune_component(&mut lock, Component::Qemu);
        assert!(component_tag(&lock, Component::Qemu).is_err());
        assert!(locked_entry(&lock, Component::VirtioWin, HostTarget::LinuxX86_64).is_ok());
        assert!(lock
            .get(
                "PowerShell/Win32-OpenSSH",
                "10.0.0.0p2-Preview",
                "OpenSSH-Win64.zip"
            )
            .is_some());
    }
}

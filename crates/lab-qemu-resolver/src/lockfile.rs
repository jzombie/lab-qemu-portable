//! `lab-qemu.lock.json` — the committed trust root.
//!
//! One lockfile represents one *tested combination*: exact tags per
//! component (e.g. `qemu-v11.1.3` + `wimlib-v1.14.5-50` +
//! `drivers-20261109`, the windows-headless tested set) plus, per target,
//! the exact file name, download URL, size, and SHA-256. A locked fetch
//! needs zero API calls: URL + hash come straight from here, and any
//! missing target or checksum mismatch fails closed.
//!
//! Generic `gh` sideloads may also record entries under `github`, keyed
//! `owner/repo@tag/asset`.

use crate::targets::{Component, HostTarget};
use github_release_resolver::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

pub const LOCKFILE_NAME: &str = "lab-qemu.lock.json";
pub const ANY_TARGET: &str = "any";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedArtifact {
    pub file: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentLock {
    pub tag: String,
    pub targets: BTreeMap<String, LockedArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubEntry {
    pub repo: String,
    pub tag: String,
    pub asset: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    pub version: u32,
    pub repo: String,
    pub components: BTreeMap<String, ComponentLock>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub github: BTreeMap<String, GithubEntry>,
}

impl Lockfile {
    pub fn new() -> Self {
        Lockfile {
            version: 1,
            repo: crate::targets::RELEASE_REPO.to_string(),
            components: BTreeMap::new(),
            github: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            Error::resolution(format!(
                "reading lockfile {}: {e} (run `lab-qemu-resolver lock --update` to create one)",
                path.display()
            ))
        })?;
        let lock: Lockfile = serde_json::from_str(&text)
            .map_err(|e| Error::resolution(format!("parsing lockfile {}: {e}", path.display())))?;
        if lock.version != 1 {
            return Err(Error::resolution(format!(
                "unsupported lockfile version {} in {} (this build reads version 1)",
                lock.version,
                path.display()
            )));
        }
        Ok(lock)
    }

    /// Atomic write (unique temp sibling via tempfile + rename into
    /// place), pretty JSON, sorted keys. The temp file lives in the
    /// target directory (same filesystem for the rename) and is
    /// deleted on any error path via RAII.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| Error::io(format!("serializing lockfile: {e}")))?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::io(format!("creating {}: {e}", parent.display())))?;
        }
        let dir = parent.unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::Builder::new()
            .prefix(".lab-qemu-lock-")
            .suffix(".tmp")
            .tempfile_in(dir)
            .map_err(|e| Error::io(format!("creating temp lockfile in {}: {e}", dir.display())))?;
        tmp.write_all(format!("{text}\n").as_bytes())
            .map_err(|e| Error::io(format!("writing lockfile: {e}")))?;
        tmp.persist(path).map_err(|e| {
            Error::io(format!(
                "installing lockfile {}: {}",
                path.display(),
                e.error
            ))
        })?;
        Ok(())
    }

    pub fn component(&self, component: Component) -> Result<&ComponentLock> {
        self.components.get(component.as_str()).ok_or_else(|| {
            Error::resolution(format!(
                "lockfile has no {} component (regenerate with `lock --update`)",
                component.as_str()
            ))
        })
    }

    pub fn tag(&self, component: Component) -> Result<&str> {
        Ok(self.component(component)?.tag.as_str())
    }

    /// Locked artifact for a component+target. virtio-win.iso is a single
    /// target-independent file stored under `any`. Fails closed when the
    /// target is not in the lock.
    pub fn artifact(&self, component: Component, target: HostTarget) -> Result<LockedArtifact> {
        let comp = self.component(component)?;
        if component == Component::VirtioWin {
            return comp.targets.get(ANY_TARGET).cloned().ok_or_else(|| {
                Error::resolution("lockfile virtio-win entry has no 'any' target".to_string())
            });
        }
        comp.targets.get(target.as_str()).cloned().ok_or_else(|| {
            Error::resolution(format!(
                "lockfile {} {} has no entry for target {} (fail closed; regenerate with `lock --update`)",
                comp.tag,
                component.as_str(),
                target.as_str()
            ))
        })
    }

    pub fn github_key(repo: &str, tag: &str, asset: &str) -> String {
        format!("{repo}@{tag}/{asset}")
    }

    pub fn github_entry(&self, repo: &str, tag: &str, asset: &str) -> Option<&GithubEntry> {
        self.github.get(&Self::github_key(repo, tag, asset))
    }

    pub fn record_github(&mut self, entry: GithubEntry) {
        let key = Self::github_key(&entry.repo, &entry.tag, &entry.asset);
        self.github.insert(key, entry);
    }
}

impl Default for Lockfile {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Lockfile {
        let mut lock = Lockfile::new();
        let mut targets = BTreeMap::new();
        targets.insert(
            "linux-x86_64".to_string(),
            LockedArtifact {
                file: "qemu-portable-linux-x86_64-11.1.4.tar.xz".into(),
                url: "https://example.invalid/qemu.tar.xz".into(),
                size: 10,
                sha256: "a".repeat(64),
            },
        );
        lock.components.insert(
            "qemu".into(),
            ComponentLock {
                tag: "qemu-v11.1.4-77".into(),
                targets,
            },
        );
        let mut vt = BTreeMap::new();
        vt.insert(
            ANY_TARGET.into(),
            LockedArtifact {
                file: "virtio-win.iso".into(),
                url: "https://example.invalid/virtio-win.iso".into(),
                size: 20,
                sha256: "b".repeat(64),
            },
        );
        lock.components.insert(
            "virtio-win".into(),
            ComponentLock {
                tag: "drivers-20261221".into(),
                targets: vt,
            },
        );
        lock
    }

    #[test]
    fn roundtrip_and_fail_closed_missing_target() {
        let lock = sample();
        let text = serde_json::to_string_pretty(&lock).unwrap();
        let back: Lockfile = serde_json::from_str(&text).unwrap();
        assert_eq!(lock, back);
        assert!(lock
            .artifact(Component::Qemu, HostTarget::LinuxX86_64)
            .is_ok());
        // Missing target fails closed (resolution), it does not guess.
        let err = lock
            .artifact(Component::Qemu, HostTarget::MacosArm64)
            .unwrap_err();
        assert_eq!(err.kind(), github_release_resolver::ErrorKind::Resolution);
        // virtio lookup ignores the concrete target.
        assert_eq!(
            lock.artifact(Component::VirtioWin, HostTarget::WindowsX86_64)
                .unwrap()
                .file,
            "virtio-win.iso"
        );
    }

    #[test]
    fn save_overwrites_atomically_without_litter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("lab-qemu.lock.json");
        let lock = sample();
        lock.save(&path).unwrap();
        assert_eq!(Lockfile::load(&path).unwrap(), lock);
        // Second save replaces in place (persist onto an existing file).
        let mut updated = lock.clone();
        updated.version = 1;
        updated.save(&path).unwrap();
        assert_eq!(Lockfile::load(&path).unwrap(), updated);
        // No temp-file litter left in the directory.
        let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["lab-qemu.lock.json".to_string()]);
    }
}

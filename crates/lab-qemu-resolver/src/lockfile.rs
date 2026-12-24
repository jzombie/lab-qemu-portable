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
use github_release_resolver::{validate_single_component, Error, Repo, Result};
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

// TODO: use schema-seal for this format (replace hand-rolled validate()).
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
                "reading lockfile {}: {e} (run `lab-qemu lock --update` to create one)",
                path.display()
            ))
        })?;
        Self::parse_text(&text, &format!("lockfile {}", path.display()))
    }

    /// Parse + validate lockfile JSON text (used for the CLI's embedded
    /// default lock; see lab-qemu-resolver's bin).
    pub fn parse_str(text: &str) -> Result<Self> {
        Self::parse_text(text, "lockfile")
    }

    fn parse_text(text: &str, source: &str) -> Result<Self> {
        let lock: Lockfile = serde_json::from_str(text)
            .map_err(|e| Error::resolution(format!("parsing {source}: {e}")))?;
        if lock.version != 1 {
            return Err(Error::resolution(format!(
                "unsupported lockfile version {} in {source} (this build reads version 1)",
                lock.version
            )));
        }
        lock.validate()
            .map_err(|e| Error::resolution(format!("invalid {source}: {e}")))?;
        Ok(lock)
    }

    /// Validation of every field other code trusts blindly:
    /// path safety (tags: each `/`-segment a single normal component —
    /// slash tags like `cli/v1.0.0` stay legal, `..`/`.` segments,
    /// separators, drive prefixes, trailing dots/spaces, and Windows
    /// reserved stems do not; asset files likewise single components),
    /// digest shape (64 lowercase-or-any-case hex), URL scheme
    /// (http/https only), and `github` map-key consistency
    /// (`key == github_key(repo, tag, asset)`). A hostile lockfile in
    /// a PR must not be able to aim downloads or cache-dir wipes
    /// outside the cache root, nor smuggle a non-HTTP URL or a
    /// malformed digest past the trust-root checks.
    fn validate(&self) -> Result<()> {
        fn validate_tag(tag: &str, what: &str) -> Result<()> {
            if tag.is_empty() {
                return Err(Error::resolution(format!("empty {what}")));
            }
            for seg in tag.split('/') {
                validate_single_component(seg, &format!("{what} segment in {tag:?}"))?;
            }
            Ok(())
        }
        fn check_digest(sha256: &str, what: &str) -> Result<()> {
            if !github_release_resolver::checksum::is_valid_sha256(sha256) {
                return Err(Error::resolution(format!(
                    "{what} sha256 {sha256:?} is not a 64-hex SHA-256"
                )));
            }
            Ok(())
        }
        fn check_url(url: &str, what: &str) -> Result<()> {
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err(Error::resolution(format!(
                    "{what} url {url:?} is not an http(s) URL"
                )));
            }
            Ok(())
        }
        for (name, comp) in &self.components {
            validate_tag(&comp.tag, &format!("{name} tag"))?;
            for art in comp.targets.values() {
                validate_single_component(&art.file, "lockfile asset file")?;
                check_digest(&art.sha256, "lockfile asset")?;
                check_url(&art.url, "lockfile asset")?;
            }
        }
        for (key, e) in &self.github {
            if *key != Self::github_key(&e.repo, &e.tag, &e.asset) {
                return Err(Error::resolution(format!(
                    "github entry key {key:?} does not match its repo/tag/asset ({:?}@{}/{})",
                    e.repo, e.tag, e.asset
                )));
            }
            Repo::parse(&e.repo)?;
            validate_tag(&e.tag, "github tag")?;
            validate_single_component(&e.asset, "github asset")?;
            check_digest(&e.sha256, "github entry")?;
            check_url(&e.url, "github entry")?;
        }
        Ok(())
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
    fn load_rejects_traversal_tag_and_asset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lab-qemu.lock.json");
        for (tag, file) in [
            ("../../evil", "qemu-portable-linux-x86_64-11.1.4.tar.xz"),
            ("qemu-v/../evil", "qemu-portable-linux-x86_64-11.1.4.tar.xz"),
            ("qemu-v11.1.4-77", "../../evil.tar.xz"),
            ("qemu-v11.1.4-77", "/abs/path.tar.xz"),
        ] {
            let mut lock = sample();
            let comp = lock.components.get_mut("qemu").unwrap();
            comp.tag = tag.to_string();
            comp.targets.get_mut("linux-x86_64").unwrap().file = file.to_string();
            lock.save(&path).unwrap();
            let err = Lockfile::load(&path).unwrap_err();
            assert_eq!(
                err.kind(),
                github_release_resolver::ErrorKind::Resolution,
                "tag={tag:?} file={file:?}"
            );
        }
        // Legit slash tags (gh) still load: segments are validated,
        // and dest-dir encoding handles the slash at the filesystem.
        let mut lock = sample();
        lock.github.insert(
            "o/r@cli/v1.0.0/a.zip".to_string(),
            GithubEntry {
                repo: "o/r".to_string(),
                tag: "cli/v1.0.0".to_string(),
                asset: "a.zip".to_string(),
                url: "https://example.invalid/a.zip".to_string(),
                size: 1,
                sha256: "c".repeat(64),
            },
        );
        lock.save(&path).unwrap();
        assert!(Lockfile::load(&path).is_ok());
    }

    #[test]
    fn load_rejects_bad_digest_url_and_github_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lab-qemu.lock.json");
        let expect_bad = |lock: &Lockfile, why: &str| {
            lock.save(&path).unwrap();
            let err = Lockfile::load(&path).unwrap_err();
            assert_eq!(
                err.kind(),
                github_release_resolver::ErrorKind::Resolution,
                "{why}"
            );
        };
        // Non-hex / wrong-length digest.
        let mut lock = sample();
        lock.components
            .get_mut("qemu")
            .unwrap()
            .targets
            .get_mut("linux-x86_64")
            .unwrap()
            .sha256 = "not-a-digest".into();
        expect_bad(&lock, "bad component sha256");
        // Non-http(s) URL scheme.
        let mut lock = sample();
        lock.components
            .get_mut("qemu")
            .unwrap()
            .targets
            .get_mut("linux-x86_64")
            .unwrap()
            .url = "file:///etc/passwd".into();
        expect_bad(&lock, "file URL");
        // github map key inconsistent with repo/tag/asset.
        let mut lock = sample();
        lock.github.insert(
            "o/r@v1/other.zip".into(),
            GithubEntry {
                repo: "o/r".into(),
                tag: "v1".into(),
                asset: "a.zip".into(),
                url: "https://example.invalid/a.zip".into(),
                size: 1,
                sha256: "c".repeat(64),
            },
        );
        expect_bad(&lock, "github key mismatch");
        // Reserved Windows stem as an asset file.
        let mut lock = sample();
        lock.components
            .get_mut("qemu")
            .unwrap()
            .targets
            .get_mut("linux-x86_64")
            .unwrap()
            .file = "NUL.tar.gz".into();
        expect_bad(&lock, "reserved device stem");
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

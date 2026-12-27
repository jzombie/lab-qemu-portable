//! The lockfile: exact pins as the trust root for zero-API locked fetches.
//!
//! Format v1 is deliberately minimal and profile-free: a `version`
//! plus `entries`, keyed `owner/repo@tag/asset`, each carrying the
//! download URL, size, and SHA-256 for that exact release asset. Any
//! consumer (a profile crate, a CLI, a library user) calls
//! [`Lockfile::load`] / [`Lockfile::save`] with whatever path it
//! chooses; grouping semantics (which entries form one tested
//! combination) belong to the caller, not the format.
//!
//! Parsing is layered: schema-seal strict structural validation
//! (field presence, JSON types, no undeclared fields at any table
//! level; map keys are data), then the semantic checks schema-seal
//! deliberately does not format-check — digest shape, URL scheme,
//! single-component path safety, and map-key consistency — in
//! `Lockfile::validate`. A hostile lockfile must not be able to aim
//! downloads or cache-dir wipes outside the cache root, nor smuggle
//! a non-HTTP URL or a malformed digest past the trust-root checks.

use crate::model::validate_single_component;
use crate::{Artifact, ChecksumSource, Error, Repo, Result};
use schema_seal::{ColumnSpec, LogicalType, TableSchema, Validate, Validator};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

/// One pinned release asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    pub repo: String,
    pub tag: String,
    pub asset: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

impl LockEntry {
    /// The locked [`Artifact`] for this entry (checksum source: lock).
    pub fn artifact(&self) -> Artifact {
        Artifact {
            repo: self.repo.clone(),
            tag: self.tag.clone(),
            asset: self.asset.clone(),
            url: self.url.clone(),
            size: self.size,
            sha256: Some(self.sha256.clone()),
            checksum_source: Some(ChecksumSource::Lock),
        }
    }
}

/// schema-seal dump mode for this format's schema lockfile:
/// **rolling**. The dumped file is the stable
/// `schemas/github-release-lockfile.schema.json` (the spec version
/// lives inside the payload), so a spec version bump rewrites the
/// same file in place as an ordinary diff instead of accumulating
/// a new `github-release-lockfile.v<N>.schema.json` per version.
/// The writer (`examples/dump_lockfile_schema.rs`) and the drift
/// gate (`committed_lockfile_schema_matches_code`) must pass the
/// same value — schema-seal resolves paths the same way on both
/// sides, and a mismatch makes the gate look for a file the writer
/// never wrote. Rolling is dump/gate mode only: the lockfile
/// *data* format version (`Lockfile::version`, currently 1) and
/// the strict validation in `parse_text` are unchanged.
#[doc(hidden)]
pub const LOCKFILE_SCHEMA_ROLLING: bool = true;

/// schema-seal spec for this format: the strict structural layer
/// (see module docs). Map keys are data, so key consistency is a
/// semantic check in `Lockfile::validate`.
#[doc(hidden)]
pub fn lockfile_schema() -> &'static TableSchema {
    static SCHEMA: OnceLock<TableSchema> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        fn col(
            name: &str,
            logical_type: LogicalType,
            nullable: bool,
            description: &str,
        ) -> ColumnSpec {
            ColumnSpec::new(name, logical_type, nullable, description)
        }
        TableSchema {
            id: "github-release-lockfile".into(),
            version: "1".into(),
            description: Some(
                "github-release lockfile wire shape (data version column must be 1).".into(),
            ),
            order_significant: false,
            columns: vec![
                col(
                    "version",
                    LogicalType::UInt32,
                    false,
                    "Lockfile format version.",
                ),
                col(
                    "entries",
                    LogicalType::Map {
                        value: Box::new(LogicalType::Table {
                            fields: vec![
                                col("repo", LogicalType::Utf8, false, "owner/repo."),
                                col("tag", LogicalType::Utf8, false, "Release tag."),
                                col("asset", LogicalType::Utf8, false, "Asset file name."),
                                col("url", LogicalType::Utf8, false, "Download URL."),
                                col("size", LogicalType::UInt64, false, "Asset size in bytes."),
                                col("sha256", LogicalType::Utf8, false, "Asset SHA-256 digest."),
                            ],
                        }),
                        nullable: false,
                    },
                    false,
                    "Exact pins, keyed owner/repo@tag/asset.",
                ),
            ],
        }
    })
}

/// Compiled strict validator, built once from the cached schema
/// (construction validates the spec and fingerprints it;
/// reconstructing per parse would repeat that on every load).
fn lockfile_validator() -> &'static Validator<'static> {
    static VALIDATOR: OnceLock<Validator<'static>> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        Validator::strict(lockfile_schema()).expect("static lockfile schema must compile")
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    pub version: u32,
    pub entries: BTreeMap<String, LockEntry>,
}

impl Lockfile {
    pub fn new() -> Self {
        Lockfile {
            version: 1,
            entries: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::resolution(format!("reading lockfile {}: {e}", path.display())))?;
        Self::parse_text(&text, &format!("lockfile {}", path.display()))
    }

    /// Parse + validate lockfile JSON text (for embedded/default locks).
    pub fn parse_str(text: &str) -> Result<Self> {
        Self::parse_text(text, "lockfile")
    }

    fn parse_text(text: &str, source: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|e| Error::resolution(format!("parsing {source}: {e}")))?;
        lockfile_validator()
            .validate(&value)
            .map_err(|e| Error::resolution(format!("invalid {source}: {e}")))?;
        let lock: Lockfile = serde_json::from_value(value)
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

    /// Semantic validation beyond schema-seal's structural layer:
    /// path safety (tags: each `/`-segment a single normal component —
    /// slash tags like `cli/v1.0.0` stay legal, `..`/`.` segments,
    /// separators, drive prefixes, trailing dots/spaces, and Windows
    /// reserved stems do not; asset files likewise single components),
    /// digest shape (64 hex), URL scheme (http/https only), and
    /// map-key consistency (`key == entry_key(repo, tag, asset)`).
    fn validate(&self) -> Result<()> {
        fn validate_tag(tag: &str) -> Result<()> {
            if tag.is_empty() {
                return Err(Error::resolution("empty tag in lockfile entry"));
            }
            for seg in tag.split('/') {
                validate_single_component(seg, &format!("tag segment in {tag:?}"))?;
            }
            Ok(())
        }
        fn check_digest(sha256: &str, what: &str) -> Result<()> {
            if !crate::checksum::is_valid_sha256(sha256) {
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
        for (key, e) in &self.entries {
            if *key != Self::entry_key(&e.repo, &e.tag, &e.asset) {
                return Err(Error::resolution(format!(
                    "entry key {key:?} does not match its repo/tag/asset ({:?}@{}/{})",
                    e.repo, e.tag, e.asset
                )));
            }
            Repo::parse(&e.repo)?;
            validate_tag(&e.tag)?;
            validate_single_component(&e.asset, "lockfile asset")?;
            check_digest(&e.sha256, "lockfile entry")?;
            check_url(&e.url, "lockfile entry")?;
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
            .prefix(".github-release-lock-")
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

    /// Map key for one entry: `owner/repo@tag/asset`.
    pub fn entry_key(repo: &str, tag: &str, asset: &str) -> String {
        format!("{repo}@{tag}/{asset}")
    }

    pub fn get(&self, repo: &str, tag: &str, asset: &str) -> Option<&LockEntry> {
        self.entries.get(&Self::entry_key(repo, tag, asset))
    }

    /// Insert (or replace) the entry for its repo/tag/asset.
    pub fn put(&mut self, entry: LockEntry) {
        let key = Self::entry_key(&entry.repo, &entry.tag, &entry.asset);
        self.entries.insert(key, entry);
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

    fn entry(repo: &str, tag: &str, asset: &str, sha: char) -> LockEntry {
        LockEntry {
            repo: repo.into(),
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
            "o/r",
            "qemu-v11.1.4-77",
            "qemu-portable-linux-x86_64-11.1.4.tar.xz",
            'a',
        ));
        lock.put(entry("o/r", "cli/v1.0.0", "a.zip", 'c'));
        lock
    }

    #[test]
    fn roundtrip_and_lookup() {
        let lock = sample();
        let text = serde_json::to_string_pretty(&lock).unwrap();
        let back: Lockfile = serde_json::from_str(&text).unwrap();
        assert_eq!(lock, back);
        let e = lock
            .get(
                "o/r",
                "qemu-v11.1.4-77",
                "qemu-portable-linux-x86_64-11.1.4.tar.xz",
            )
            .unwrap();
        let artifact = e.artifact();
        assert_eq!(artifact.sha256.as_deref(), Some(e.sha256.as_str()));
        assert_eq!(artifact.checksum_source, Some(ChecksumSource::Lock));
        assert!(lock.get("o/r", "qemu-v11.1.4-77", "nope.zip").is_none());
        // Slash tags key and validate (segments are single components).
        assert!(lock.get("o/r", "cli/v1.0.0", "a.zip").is_some());
    }

    #[test]
    fn load_rejects_traversal_tag_and_asset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.json");
        for (tag, asset) in [
            ("../../evil", "a.tar.xz"),
            ("qemu-v/../evil", "a.tar.xz"),
            ("qemu-v11.1.4-77", "../../evil.tar.xz"),
            ("qemu-v11.1.4-77", "/abs/path.tar.xz"),
            ("qemu-v11.1.4-77", "NUL.tar.gz"),
        ] {
            let mut lock = Lockfile::new();
            lock.put(entry("o/r", tag, asset, 'a'));
            lock.save(&path).unwrap();
            let err = Lockfile::load(&path).unwrap_err();
            assert_eq!(
                err.kind(),
                crate::ErrorKind::Resolution,
                "tag={tag:?} asset={asset:?}"
            );
        }
    }

    #[test]
    fn load_rejects_bad_digest_url_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.json");
        let expect_bad = |lock: &Lockfile, why: &str| {
            lock.save(&path).unwrap();
            let err = Lockfile::load(&path).unwrap_err();
            assert_eq!(err.kind(), crate::ErrorKind::Resolution, "{why}");
        };
        let mut lock = sample();
        lock.entries.values_mut().next().unwrap().sha256 = "not-a-digest".into();
        expect_bad(&lock, "bad sha256");
        let mut lock = sample();
        lock.entries.values_mut().next().unwrap().url = "file:///etc/passwd".into();
        expect_bad(&lock, "file URL");
        // Map key inconsistent with repo/tag/asset.
        let mut lock = sample();
        lock.entries
            .insert("o/r@v1/other.zip".into(), entry("o/r", "v1", "a.zip", 'c'));
        expect_bad(&lock, "key mismatch");
    }

    #[test]
    fn load_rejects_undeclared_fields_via_schema_seal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.json");
        let text = serde_json::to_string_pretty(&sample()).unwrap();
        for mutate in [
            |v: &mut serde_json::Value| {
                v["surprise"] = serde_json::json!(1);
            },
            |v: &mut serde_json::Value| {
                let key = v["entries"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .next()
                    .unwrap()
                    .clone();
                v["entries"][key]["surprise"] = serde_json::json!(1);
            },
        ] {
            let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
            mutate(&mut value);
            std::fs::write(&path, value.to_string()).unwrap();
            let err = Lockfile::load(&path).unwrap_err();
            assert_eq!(err.kind(), crate::ErrorKind::Resolution, "{err}");
        }
    }

    fn schemas_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas")
    }

    #[test]
    fn committed_lockfile_schema_matches_code() {
        schema_seal::testing::assert_lockfiles_match(
            &[lockfile_schema().clone()],
            &schemas_dir(),
            LOCKFILE_SCHEMA_ROLLING,
        );
    }

    #[test]
    fn save_overwrites_atomically_without_litter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("lock.json");
        let lock = sample();
        lock.save(&path).unwrap();
        assert_eq!(Lockfile::load(&path).unwrap(), lock);
        let mut updated = lock.clone();
        updated.put(entry("o/r", "v2", "b.zip", 'd'));
        updated.save(&path).unwrap();
        assert_eq!(Lockfile::load(&path).unwrap(), updated);
        let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["lock.json".to_string()]);
    }
}

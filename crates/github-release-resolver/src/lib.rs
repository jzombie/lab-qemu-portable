//! `github-release-resolver` — a lockfile-first GitHub Release resolver.
//!
//! Given an `owner/repo`, a ref (exact tag / `latest` / latest-by-tag-prefix)
//! and an asset selector, resolve a typed [`Artifact`]. Tags can also be
//! resolved straight to their commit SHA ([`GithubClient::resolve_tag_commit`],
//! dereferencing annotated tags) for pinning by immutable commit instead of
//! movable tag. Then fetch the artifact with
//! streaming download, SHA-256 verification, an atomic verified cache, and
//! safe extraction. No knowledge of any particular project's releases.
//!
//! The HTTP/cache mechanism follows windows-headless's proven downloader
//! shape, on the current stack: async `reqwest` + `reqwest-drive`
//! middleware (SIMD single-file response cache with throttling/backoff for
//! API + sidecar reads; `CacheBypass` streaming for multi-hundred-MB asset
//! downloads), with `cache-manager` owning cache-root discovery, groups,
//! and the post-extraction writable-tree sweep. Artifact installs reuse a
//! complete cache tree with zero network, stage-verify-extract under an
//! advisory lock, and rename atomically into place.
//!
//! Checksum trust order is always:
//! lock entry -> API digest -> checksum sidecar / `SHA256SUMS` asset in the
//! same release -> computed on first fetch (trust-on-first-use, only when
//! the caller explicitly allows it for a lock/update step).
//!
//! ```no_run
//! use github_release_resolver::{
//!     ensure_cached, AssetSelector, EnsureRequest, GithubClient, Ref, Repo,
//! };
//! use std::path::PathBuf;
//!
//! #[tokio::main(flavor = "current_thread")]
//! async fn main() {
//!     let client = GithubClient::new(std::env::var("GITHUB_TOKEN").ok()).unwrap();
//!     let repo = Repo::parse("PowerShell/Win32-OpenSSH").unwrap();
//!     let (_release, artifact) = client
//!         .resolve_release(
//!             &repo,
//!             &Ref::Exact("10.0.0.0p2-Preview".into()),
//!             &AssetSelector::Exact("OpenSSH-Win64.zip".into()),
//!         )
//!         .await
//!         .unwrap();
//!     let dest = PathBuf::from("/tmp/cache/OpenSSH");
//!     let fetched = ensure_cached(&client, EnsureRequest::new(artifact, dest))
//!         .await
//!         .unwrap();
//!     println!("cached at {}", fetched.dest_dir.display());
//! }
//! ```
//!
//! This crate is library-only by design; CLIs are built on top of this API
//! (see `lab-qemu-resolver`, which adds its profile commands plus a generic
//! `gh` passthrough). Async entry points need a tokio runtime in the caller.

pub mod checksum;
pub mod client;
pub mod error;
pub mod extract;
pub mod fetch;
pub mod lockfile;
pub mod model;

pub use checksum::{
    hex_digest, parse_sha256sums, parse_sidecar, sha256_file, sha256_file_async, sha256_hex,
};
pub use client::{artifact_for, DownloadedFile, GithubClient, DEFAULT_BASE_URL};
pub use error::{Error, ErrorKind, Result};
pub use extract::{extract_archive, is_archive_asset, ExtractOptions};
pub use fetch::{ensure_cached, marker_matches, EnsureRequest, Fetched, MARKER_FILE};
pub use lockfile::{LockEntry, Lockfile};
pub use model::{
    artifact_from, glob_match, is_windows_reserved_component, resolve_from_releases, select_asset,
    select_release, validate_single_component, Artifact, AssetSelector, ChecksumSource, Ref,
    Release, ReleaseAsset, Repo,
};

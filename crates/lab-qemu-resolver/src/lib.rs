//! `lab-qemu-resolver` — the lab-qemu-portable profile on top of
//! `github-release-resolver`, plus the `lab-qemu-resolver` CLI.
//!
//! The generic core owns the mechanics (given an exact repo/tag/asset:
//! download -> verify -> cache -> safe-extract). This crate owns the
//! semantics every consumer would otherwise re-encode:
//!
//! * the three independent tag streams in `jzombie/lab-qemu-portable`
//!   (`qemu-v*`, `wimlib-v*`, `drivers-*`) and their host-target ->
//!   asset mapping, including the irregular Windows suffixes;
//! * the established cache layout under a cache-manager root
//!   (`qemu-portable/<tag>/<target>/`, `wimlib-portable/<tag>/<target>/`,
//!   versioned `virtio-win/<tag>/`, `gh/<owner>/<repo>/<tag>/<asset>/`),
//!   reused only when a destination holds both the verified kept
//!   archive and its provenance marker (plus the extracted binaries);
//! * the cache-root lockfile (`lab-qemu.lock.json`): a generic
//!   `github-release-resolver` lockfile whose entries are the exact
//!   per-target pins of one tested combination (one tag per
//!   component stream) plus any generic `gh` sideloads (e.g.
//!   Win32-OpenSSH zips) — the trust root for zero-API locked fetches;
//! * `virtio-win.iso` as a cached file (never extracted), whose live
//!   `.sha256` sidecar must match the lock/digest hash;
//! * the Linux glibc >= 2.35 baseline of the portable builds, surfaced
//!   as verify/preflight checks;
//! * `paths` locations: `{ qemu_system, qemu_img, wimlib_imagex, virtio_iso }`.
//!
//! Cache-root resolution follows windows-headless's `cache.rs` shape via
//! `cache_manager::CacheResolver`: explicit path, then
//! `$LAB_QEMU_CACHE_DIR`, then workspace discovery, then the OS user
//! cache — announced as `cache: <path> (<source>)` by the CLI.
//!
//! The CLI itself lives in [`cli`]; `src/main.rs` is a thin wrapper
//! around `cli::run`, so the binary adds no logic of its own.

pub mod cache;
pub mod cli;
pub mod lockfile;
pub mod profile;
pub mod targets;

pub use cache::{announce_cache, cache_root_at, resolve_cache_root, CACHE_DIR_ENV};
pub use github_release_resolver::{LockEntry, Lockfile};
pub use lockfile::{component_tag, locked_entry, LOCKFILE_NAME};
pub use profile::{
    dest_dir, fetch_live, fetch_locked, filter_releases, gh_dest_dir, gh_locked_artifact,
    gh_resolve, gh_resolve_ref, glibc_preflight, interpret_pin, list_live_releases, locate_in_dest,
    locate_paths, parse_gh_spec, resolve_live, update_lock, verify_cached_artifact_at,
    verify_locked, GhResolved, LocatedPaths, PinSpec, PreflightCheck, ProfileFetch, VerifyCheck,
    VerifyReport, GLIBC_FLOOR,
};
pub use targets::{asset_pattern, Component, HostTarget, RELEASE_REPO};

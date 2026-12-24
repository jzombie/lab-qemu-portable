//! Cache-root resolution, ported from windows-headless `src/cache.rs`
//! (which itself is a thin wrapper over `cache_manager::CacheResolver`):
//! explicit `--cache-dir` wins, then `$LAB_QEMU_CACHE_DIR`, then Cargo
//! workspace discovery (`<workspace>/.cache`), then the OS user cache.
//! Never a silent `<cwd>/.cache`. Callers announce the winner on stderr
//! (`cache: <path> (<source>)`) per the cache-manager convention.

use cache_manager::{CacheResolver, CacheRoot, CacheSource};
use github_release_resolver::{Error, Result};

pub const OS_CACHE_QUALIFIER: &str = "com";
pub const OS_CACHE_ORGANIZATION: &str = "jzombie";
pub const OS_CACHE_APPLICATION: &str = "lab-qemu-portable";
pub const CACHE_DIR_ENV: &str = "LAB_QEMU_CACHE_DIR";

pub fn resolve_cache_root(
    explicit: Option<std::path::PathBuf>,
) -> Result<(CacheRoot, CacheSource)> {
    let resolver = CacheResolver {
        explicit,
        env_var: Some(CACHE_DIR_ENV.to_string()),
        project_dirs: Some((
            OS_CACHE_QUALIFIER.to_string(),
            OS_CACHE_ORGANIZATION.to_string(),
            OS_CACHE_APPLICATION.to_string(),
        )),
        ..CacheResolver::default()
    };
    resolver.resolve().map_err(|e| {
        Error::io(format!(
            "no cache location: set ${CACHE_DIR_ENV} or pass --cache-dir, or run from \
             inside a Cargo workspace checkout (installed runs fall back to the OS \
             user cache automatically): {e}"
        ))
    })
}

/// Format the announcement line for a resolved cache root.
pub fn announce_cache(root: &CacheRoot, source: CacheSource) -> String {
    format!("cache: {} ({source:?})", root.path().display())
}

/// A `CacheRoot` pinned to an explicit path (library callers that already
/// resolved their root, and tests).
pub fn cache_root_at(path: impl Into<std::path::PathBuf>) -> CacheRoot {
    CacheRoot::from_root(path)
}

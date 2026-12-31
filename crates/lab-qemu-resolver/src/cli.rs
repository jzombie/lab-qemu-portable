//! CLI implementation for the `lab-qemu-resolver` binary: profile
//! commands for the lab-qemu-portable streams (`resolve`, `fetch`,
//! `verify`, `lock`, `paths`, `list`) plus a generic `gh` passthrough
//! for sideloading any GitHub release asset with the same machinery.
//! `src/main.rs` is a thin wrapper that only calls [`run`].
//!
//! Exit codes: `0` ok, `2` usage, `3` resolution, `4` download,
//! `5` verification, `6` extraction, `7` io/cache.

use crate::{
    announce_cache, asset_pattern, component_tag, dest_dir, fetch_live, fetch_locked,
    filter_releases, gh_dest_dir, gh_locked_artifact, gh_resolve, glibc_preflight,
    list_live_releases, locate_in_dest, locate_paths, locked_entry, parse_gh_spec,
    resolve_cache_root, resolve_live, update_lock, verify_cached_artifact_at, verify_locked,
    Component, HostTarget, LocatedPaths, LockEntry, Lockfile, VerifyCheck, VerifyReport,
    LOCKFILE_NAME, RELEASE_REPO,
};
use cache_manager::CacheRoot;
use clap::{Parser, Subcommand};
use github_release_resolver::{
    ensure_cached, AssetSelector, EnsureRequest, Error, ErrorKind, GithubClient, Release, Repo,
};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// Machine-readable JSON on stdout (progress/errors stay on stderr).
    #[arg(long, global = true)]
    json: bool,
    /// Fail closed on the committed lockfile (default when a lockfile is
    /// present): zero API calls, missing target/checksum = error.
    #[arg(long, global = true)]
    locked: bool,
    /// Cache root override (wins over $LAB_QEMU_CACHE_DIR, workspace
    /// discovery, and the OS user cache).
    #[arg(long, global = true, value_name = "DIR", hide_short_help = true)]
    cache_dir: Option<PathBuf>,
    /// Host platform override, e.g. `linux-x86_64`, `macos-arm64`,
    /// `windows-x86_64` (default: current host).
    #[arg(long, global = true, value_name = "OS-ARCH", hide_short_help = true)]
    target: Option<String>,
    /// Lockfile path (default: `<cache>/lab-qemu.lock.json`, embedded
    /// default pins until `lock --update` writes one; $LAB_QEMU_LOCKFILE
    /// also respected).
    #[arg(long, global = true, value_name = "PATH", hide_short_help = true)]
    lockfile: Option<PathBuf>,
    /// GitHub token (default: $GITHUB_TOKEN, then $GH_TOKEN).
    #[arg(long, global = true, value_name = "PAT", hide_short_help = true)]
    token: Option<String>,
    /// GitHub API base URL override (advanced/testing).
    #[arg(long, global = true, value_name = "URL", hide = true)]
    api_base_url: Option<String>,
    /// Suppress progress output.
    #[arg(short = 'q', long, global = true)]
    quiet: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Download + verify + cache + extract. Defaults to qemu only;
    /// --all adds wimlib and virtio-win.iso. Locked (zero API calls)
    /// unless --pin names a component.
    Fetch {
        /// Component: qemu | wimlib | virtio-win (default: qemu).
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        #[arg(long)]
        pin: Option<String>,
        /// Fetch every component (qemu + wimlib + virtio-win, ~950 MB).
        #[arg(long)]
        all: bool,
    },
    /// Locate already-cached binaries (never downloads).
    Paths {
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
    },
    /// Check cached artifacts against the lock (or a live --pin).
    Verify {
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        #[arg(long)]
        pin: Option<String>,
        /// Also require lock entries for every published target.
        #[arg(long = "all-targets")]
        all_targets: bool,
    },
    /// Resolve one component+target to a concrete artifact.
    Resolve {
        /// Component: qemu | wimlib | virtio-win.
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        /// Exact tag, series prefix (e.g. qemu-v11.1.4), or `latest`.
        #[arg(long)]
        pin: Option<String>,
    },
    /// Read lab-qemu.lock.json (or the embedded pins), or regenerate
    /// a local lockfile with --update.
    Lock {
        #[arg(long)]
        update: bool,
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        #[arg(long)]
        pin: Option<String>,
    },
    /// List releases live from GitHub, newest first. No download.
    /// With a component, only that stream is shown.
    #[command(alias = "releases")]
    List {
        /// Component: qemu | wimlib | virtio-win (default: all streams).
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        /// Show at most N newest releases (default: all).
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Generic GitHub passthrough (any repo, same machinery).
    Gh {
        #[command(subcommand)]
        cmd: GhCommand,
    },
}

#[derive(Subcommand, Debug)]
enum GhCommand {
    /// List releases of `owner/repo` live, newest first. No download.
    #[command(alias = "releases")]
    List {
        /// e.g. jzombie/lab-qemu-portable
        repo: String,
        /// Show at most N newest releases (default: all).
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Resolve `owner/repo@<ref>` with an asset pattern.
    Resolve {
        /// e.g. PowerShell/Win32-OpenSSH@10.0.0.0p2-Preview
        spec: String,
        #[arg(long, value_name = "PATTERN")]
        asset: Option<String>,
    },
    /// Fetch `owner/repo@<ref>` asset into `gh/<owner>/<repo>/<tag>/<asset>/`.
    Fetch {
        spec: String,
        /// Asset name/pattern (alternative to --asset).
        asset_pos: Option<String>,
        #[arg(long, value_name = "PATTERN")]
        asset: Option<String>,
    },
}

enum Failure {
    Usage(String),
    Core(Error),
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Failure::Core(e)
    }
}
type FResult<T> = Result<T, Failure>;

impl Failure {
    fn exit_code(&self) -> u8 {
        match self {
            Failure::Usage(_) => 2,
            Failure::Core(e) => match e.kind() {
                ErrorKind::Resolution => 3,
                ErrorKind::Download => 4,
                ErrorKind::Verification => 5,
                ErrorKind::Extraction => 6,
                ErrorKind::Io => 7,
            },
        }
    }
    fn kind_str(&self) -> &'static str {
        match self {
            Failure::Usage(_) => "usage",
            Failure::Core(e) => e.kind().as_str(),
        }
    }
    fn message(&self) -> String {
        match self {
            Failure::Usage(m) => m.clone(),
            Failure::Core(e) => e.to_string(),
        }
    }
}

fn usage(msg: impl Into<String>) -> Failure {
    Failure::Usage(msg.into())
}

struct ProgressPrinter {
    quiet: bool,
    last: Instant,
    start: Instant,
    done: u64,
    total: u64,
}
impl ProgressPrinter {
    fn new(quiet: bool) -> Self {
        let now = Instant::now();
        ProgressPrinter {
            quiet,
            last: now,
            start: now,
            done: 0,
            total: 0,
        }
    }
    fn add(&mut self, done: u64, total: u64) {
        self.done = done;
        self.total = total;
        if self.quiet {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last).as_secs() >= 1 {
            self.last = now;
            eprintln!(
                "{}",
                format_progress(done, total, now.duration_since(self.start).as_secs_f64())
            );
        }
    }
    fn finish(&mut self) {
        if !self.quiet && self.done > 0 {
            eprintln!(
                "{}",
                format_progress(
                    self.done,
                    self.total,
                    Instant::now().duration_since(self.start).as_secs_f64()
                )
            );
        }
    }
}

fn fmt_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_progress(done: u64, total: u64, elapsed_secs: f64) -> String {
    let speed = done as f64 / elapsed_secs.max(0.001);
    if total > 0 {
        format!(
            "downloaded {}/{} ({:.0}%, {}/s)",
            fmt_size(done),
            fmt_size(total),
            done as f64 / total as f64 * 100.0,
            fmt_size(speed as u64)
        )
    } else {
        format!(
            "downloaded {} ({}/s)",
            fmt_size(done),
            fmt_size(speed as u64)
        )
    }
}

/// The lock file: the tested pins shipped in the binary, as the
/// single embedded constant. Tier-3 fallback when neither an
/// explicit lockfile nor `<cache_root>/lab-qemu.lock.json` exists,
/// so first-run fetch/resolve/verify need zero GitHub API calls and
/// write nothing to the working directory.
const EMBEDDED_LAB_QEMU_LOCKFILE: &str = r##"{
  "version": 1,
  "entries": {
    "jzombie/lab-qemu-portable@drivers-20261221/virtio-win.iso": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "drivers-20261221",
      "asset": "virtio-win.iso",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/drivers-20261221/virtio-win.iso",
      "size": 877373440,
      "sha256": "303f7ae40dad495d6ae474fdc571df58958a4dbc5c37a522d80f9a203867949d"
    },
    "jzombie/lab-qemu-portable@qemu-v11.1.4-77/qemu-portable-linux-aarch64-11.1.4.tar.xz": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "qemu-v11.1.4-77",
      "asset": "qemu-portable-linux-aarch64-11.1.4.tar.xz",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/qemu-v11.1.4-77/qemu-portable-linux-aarch64-11.1.4.tar.xz",
      "size": 71868424,
      "sha256": "5bf617e40e22a88c7df8dc61d16d932f7c319643a674e05b48bc57f56bc0cb32"
    },
    "jzombie/lab-qemu-portable@qemu-v11.1.4-77/qemu-portable-linux-x86_64-11.1.4.tar.xz": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "qemu-v11.1.4-77",
      "asset": "qemu-portable-linux-x86_64-11.1.4.tar.xz",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/qemu-v11.1.4-77/qemu-portable-linux-x86_64-11.1.4.tar.xz",
      "size": 66195832,
      "sha256": "e06856bdb5f8081b00527e7a9a347eb2f0a0526b0b924cd62e69930df5b6228c"
    },
    "jzombie/lab-qemu-portable@qemu-v11.1.4-77/qemu-portable-macos-arm64-11.1.4.tar.gz": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "qemu-v11.1.4-77",
      "asset": "qemu-portable-macos-arm64-11.1.4.tar.gz",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/qemu-v11.1.4-77/qemu-portable-macos-arm64-11.1.4.tar.gz",
      "size": 35443989,
      "sha256": "08f981297451fcb5a588522dcf02697a798b2fb0bce565a30ebff292d6e1d66a"
    },
    "jzombie/lab-qemu-portable@qemu-v11.1.4-77/qemu-portable-win-arm64-CLANGARM64-11.1.4.zip": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "qemu-v11.1.4-77",
      "asset": "qemu-portable-win-arm64-CLANGARM64-11.1.4.zip",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/qemu-v11.1.4-77/qemu-portable-win-arm64-CLANGARM64-11.1.4.zip",
      "size": 221321454,
      "sha256": "be4e09e0933948c68e116bd26cf9784bbe6eb13ac2898f8e54b72dd87b402b10"
    },
    "jzombie/lab-qemu-portable@qemu-v11.1.4-77/qemu-portable-win-x64-UCRT64-11.1.4.zip": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "qemu-v11.1.4-77",
      "asset": "qemu-portable-win-x64-UCRT64-11.1.4.zip",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/qemu-v11.1.4-77/qemu-portable-win-x64-UCRT64-11.1.4.zip",
      "size": 173874779,
      "sha256": "302e44b89a951e6d02e9706f5fda226ed9216e8f96eb722752d8d3b916a2af2e"
    },
    "jzombie/lab-qemu-portable@wimlib-v1.14.5-62/wimlib-portable-linux-aarch64-1.14.5.tar.xz": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "wimlib-v1.14.5-62",
      "asset": "wimlib-portable-linux-aarch64-1.14.5.tar.xz",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/wimlib-v1.14.5-62/wimlib-portable-linux-aarch64-1.14.5.tar.xz",
      "size": 1246960,
      "sha256": "49faa8407e659d3fde0468cdcc8e6e6dfeafed4c200a27b0f00b8a758f292d74"
    },
    "jzombie/lab-qemu-portable@wimlib-v1.14.5-62/wimlib-portable-linux-x86_64-1.14.5.tar.xz": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "wimlib-v1.14.5-62",
      "asset": "wimlib-portable-linux-x86_64-1.14.5.tar.xz",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/wimlib-v1.14.5-62/wimlib-portable-linux-x86_64-1.14.5.tar.xz",
      "size": 1365644,
      "sha256": "53de554989750efcdb8bbe8589a12aa760ab50fa8f20319aaa67d814d7d946de"
    },
    "jzombie/lab-qemu-portable@wimlib-v1.14.5-62/wimlib-portable-macos-arm64-1.14.5.tar.gz": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "wimlib-v1.14.5-62",
      "asset": "wimlib-portable-macos-arm64-1.14.5.tar.gz",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/wimlib-v1.14.5-62/wimlib-portable-macos-arm64-1.14.5.tar.gz",
      "size": 1736529,
      "sha256": "d71647745e1e28d25f587e302d2ab928e5de239cd09d1d1dc06bfc3d355df38e"
    },
    "jzombie/lab-qemu-portable@wimlib-v1.14.5-62/wimlib-portable-win-x64-UCRT64-1.14.5.zip": {
      "repo": "jzombie/lab-qemu-portable",
      "tag": "wimlib-v1.14.5-62",
      "asset": "wimlib-portable-win-x64-UCRT64-1.14.5.zip",
      "url": "https://github.com/jzombie/lab-qemu-portable/releases/download/wimlib-v1.14.5-62/wimlib-portable-win-x64-UCRT64-1.14.5.zip",
      "size": 3182432,
      "sha256": "941e84eddf2adbba67113107a38bdcb55f58aab58b731b34b4f74cf411ad62b1"
    }
  }
}"##;

struct Ctx {
    json: bool,
    quiet: bool,
    locked: bool,
    explicit_cache: Option<PathBuf>,
    /// `--lockfile` / `$LAB_QEMU_LOCKFILE` when given. A missing
    /// explicitly-named lockfile is an error, never a silent fallback
    /// to the cache or embedded locks.
    explicit_lockfile: Option<PathBuf>,
    target: HostTarget,
    token: Option<String>,
    api_base_url: String,
}

impl Ctx {
    fn cache_root(&self) -> FResult<(CacheRoot, cache_manager::CacheSource)> {
        let (root, source) = resolve_cache_root(self.explicit_cache.clone())?;
        if !self.quiet {
            eprintln!("{}", announce_cache(&root, source));
        }
        Ok((root, source))
    }
    fn client(&self, root: &CacheRoot) -> FResult<GithubClient> {
        let group = root.group("reqwest-drive");
        group
            .ensure_dir()
            .map_err(|e| Error::io(format!("creating reqwest-drive cache group: {e}")))?;
        let cache_file = group.entry_path("cache_storage.bin");
        Ok(GithubClient::with_cache_file(
            self.token.clone(),
            &self.api_base_url,
            &cache_file,
        )?)
    }
    /// Effective lockfile path: explicit wins; otherwise
    /// `<cache_root>/lab-qemu.lock.json`. Never the working directory.
    fn lockfile_path(&self, root: &CacheRoot) -> PathBuf {
        self.explicit_lockfile
            .clone()
            .unwrap_or_else(|| root.path().join(LOCKFILE_NAME))
    }
    fn lockfile_file_exists(&self, root: &CacheRoot) -> bool {
        self.lockfile_path(root).is_file()
    }
    /// Load the effective lock, in precedence order: explicit path
    /// (strict — missing is an error), then the cache-root lockfile,
    /// then the embedded tested pins.
    fn load_lock(&self, root: &CacheRoot) -> FResult<Lockfile> {
        let path = self.lockfile_path(root);
        if path.is_file() || self.explicit_lockfile.is_some() {
            Ok(Lockfile::load(&path)?)
        } else {
            Ok(Lockfile::parse_str(EMBEDDED_LAB_QEMU_LOCKFILE)?)
        }
    }
    /// Load the effective lock for read-only commands. An explicit
    /// `--lockfile`/`$LAB_QEMU_LOCKFILE` is read directly — no
    /// cache-root discovery (and no `cache:` announcement) at all, so
    /// offline lockfile queries work in minimal containers. Without
    /// an explicit path this falls back to the normal cache-root
    /// lookup (tier 2, then embedded).
    fn load_lock_offline(&self) -> FResult<Lockfile> {
        if let Some(path) = &self.explicit_lockfile {
            return Ok(Lockfile::load(path)?);
        }
        let (root, _src) = self.cache_root()?;
        self.load_lock(&root)
    }
}

// Lockfile writes (`gh fetch` recording, `lock --update`) rely on
// Lockfile::save's atomic temp-file rename only: the file is never
// torn, but load→modify→save is not serialized across processes —
// concurrent writers in one working directory are user error (last
// writer wins), mirroring concurrent `cargo update` runs.

fn merge_component(positional: Option<String>, flag: Option<String>) -> FResult<Option<Component>> {
    match (positional, flag) {
        (Some(a), Some(b)) => {
            let ca = Component::parse(&a)?;
            let cb = Component::parse(&b)?;
            if ca != cb {
                Err(usage(format!(
                    "conflicting components {a:?} and --component {b:?}"
                )))
            } else {
                Ok(Some(ca))
            }
        }
        (Some(a), None) => Ok(Some(Component::parse(&a)?)),
        (None, Some(b)) => Ok(Some(Component::parse(&b)?)),
        (None, None) => Ok(None),
    }
}

fn selector_from(pattern: &str) -> AssetSelector {
    if pattern.contains('*') || pattern.contains('?') {
        AssetSelector::Glob(pattern.to_string())
    } else {
        AssetSelector::Exact(pattern.to_string())
    }
}

fn print_json(ctx: &Ctx, value: &serde_json::Value) {
    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
        );
    }
}

fn artifact_json(
    component: Component,
    target: HostTarget,
    artifact: &github_release_resolver::Artifact,
) -> serde_json::Value {
    serde_json::json!({
        "component": component.as_str(),
        "repo": artifact.repo,
        "tag": artifact.tag,
        "target": target.as_str(),
        "file": artifact.asset,
        "asset": artifact.asset,
        "url": artifact.url,
        "size": artifact.size,
        "sha256": artifact.sha256,
        "checksum_source": artifact.checksum_source.map(|s| s.as_str()),
    })
}

/// Binary entry point (called by the thin `src/main.rs` wrapper):
/// parse arguments, dispatch, and map failures to exit codes.
pub async fn run() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match dispatch(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            let code = f.exit_code();
            if json {
                eprintln!(
                    "{}",
                    serde_json::json!({"error": f.message(), "kind": f.kind_str()})
                );
            } else if matches!(f, Failure::Usage(_)) {
                eprintln!("usage error: {}", f.message());
            } else {
                eprintln!("error: {}", f.message());
            }
            ExitCode::from(code)
        }
    }
}

async fn dispatch(cli: Cli) -> FResult<()> {
    let target = match &cli.target {
        Some(t) => HostTarget::parse(t)?,
        None => HostTarget::host()?,
    };
    let token = cli.token.clone().or_else(|| {
        ["GITHUB_TOKEN", "GH_TOKEN"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .map(|s| s.trim().to_string())
            .find(|s| !s.is_empty())
    });
    let explicit_lockfile = cli.lockfile.clone().or_else(|| {
        std::env::var("LAB_QEMU_LOCKFILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    });
    let ctx = Ctx {
        json: cli.json,
        quiet: cli.quiet,
        locked: cli.locked,
        explicit_cache: cli.cache_dir.clone(),
        explicit_lockfile,
        target,
        token,
        api_base_url: cli
            .api_base_url
            .clone()
            .unwrap_or_else(|| github_release_resolver::DEFAULT_BASE_URL.to_string()),
    };

    match cli.command {
        Command::Resolve {
            component,
            component_flag,
            pin,
        } => cmd_resolve(&ctx, merge_component(component, component_flag)?, pin).await,
        Command::Fetch {
            component,
            component_flag,
            pin,
            all,
        } => cmd_fetch(&ctx, merge_component(component, component_flag)?, pin, all).await,
        Command::Verify {
            component,
            component_flag,
            pin,
            all_targets,
        } => {
            cmd_verify(
                &ctx,
                merge_component(component, component_flag)?,
                pin,
                all_targets,
            )
            .await
        }
        Command::Lock {
            update,
            component,
            component_flag,
            pin,
        } => {
            cmd_lock(
                &ctx,
                update,
                merge_component(component, component_flag)?,
                pin,
            )
            .await
        }
        Command::Paths {
            component,
            component_flag,
        } => cmd_paths(&ctx, merge_component(component, component_flag)?).await,
        Command::List {
            component,
            component_flag,
            limit,
        } => cmd_list(&ctx, merge_component(component, component_flag)?, limit).await,
        Command::Gh { cmd } => cmd_gh(&ctx, cmd).await,
    }
}

async fn cmd_resolve(ctx: &Ctx, component: Option<Component>, pin: Option<String>) -> FResult<()> {
    if ctx.locked && pin.is_some() {
        return Err(usage("--pin cannot be combined with --locked"));
    }
    match component {
        Some(comp) => {
            if let Some(pin) = &pin {
                // Live lookup needs a client (and thus a cache root);
                // locked resolution reads the effective lock directly
                // (explicit path bypasses cache discovery entirely).
                let (root, _src) = ctx.cache_root()?;
                let client = ctx.client(&root)?;
                let (_rel, artifact) = resolve_live(&client, comp, pin, ctx.target).await?;
                let v = artifact_json(comp, ctx.target, &artifact);
                if ctx.json {
                    print_json(ctx, &v);
                } else {
                    println!("{} {}", comp.as_str(), artifact.tag);
                    println!("  file:   {}", artifact.asset);
                    println!("  url:    {}", artifact.url);
                    println!("  size:   {}", artifact.size);
                    println!(
                        "  sha256: {}",
                        artifact.sha256.as_deref().unwrap_or("<none>")
                    );
                }
                Ok(())
            } else {
                let lock = ctx.load_lock_offline()?;
                let locked = locked_entry(&lock, comp, ctx.target)?;
                let v = serde_json::json!({
                    "component": comp.as_str(), "repo": locked.repo, "tag": locked.tag,
                    "target": ctx.target.as_str(), "file": locked.asset, "asset": locked.asset,
                    "url": locked.url, "size": locked.size, "sha256": locked.sha256,
                    "checksum_source": "lock",
                });
                if ctx.json {
                    print_json(ctx, &v);
                } else {
                    println!("{} {}", comp.as_str(), v["tag"]);
                    println!("  file:   {}", v["file"]);
                    println!("  sha256: {}", v["sha256"]);
                }
                Ok(())
            }
        }
        None => {
            if pin.is_some() {
                return Err(usage("--pin needs a component"));
            }
            let lock = ctx.load_lock_offline()?;
            let mut artifacts = Vec::new();
            for comp in Component::all() {
                let locked = locked_entry(&lock, comp, ctx.target)?;
                artifacts.push(serde_json::json!({
                    "component": comp.as_str(), "repo": locked.repo, "tag": locked.tag,
                    "target": ctx.target.as_str(), "file": locked.asset, "asset": locked.asset,
                    "url": locked.url, "size": locked.size, "sha256": locked.sha256,
                    "checksum_source": "lock",
                }));
            }
            let v = serde_json::json!({ "artifacts": artifacts });
            if ctx.json {
                print_json(ctx, &v);
            } else {
                for a in v["artifacts"].as_array().unwrap() {
                    println!("{} {}", a["component"], a["tag"]);
                }
            }
            Ok(())
        }
    }
}

async fn cmd_fetch(
    ctx: &Ctx,
    component: Option<Component>,
    pin: Option<String>,
    all: bool,
) -> FResult<()> {
    if ctx.locked && pin.is_some() {
        return Err(usage("--pin cannot be combined with --locked"));
    }
    if all && component.is_some() {
        return Err(usage(
            "--all fetches every component; drop the component argument",
        ));
    }
    let (root, _src) = ctx.cache_root()?;
    let mut progress = ProgressPrinter::new(ctx.quiet);
    let fetched = if let Some(pin) = &pin {
        let Some(comp) = component else {
            return Err(usage("fetch --pin needs a component"));
        };
        let client = ctx.client(&root)?;
        vec![
            fetch_live(&client, &root, comp, pin, ctx.target, &mut |d, t| {
                progress.add(d, t)
            })
            .await?,
        ]
    } else {
        let lock = ctx.load_lock(&root)?;
        // Bare fetch defaults to qemu only (~35 MB); --all pulls wimlib
        // and the 877 MB virtio-win.iso too.
        let comps: Vec<Component> = match component {
            Some(c) => vec![c],
            None if all => Component::all().to_vec(),
            None => vec![Component::Qemu],
        };
        let client = ctx.client(&root)?;
        fetch_locked(&client, &lock, &root, &comps, ctx.target, &mut |d, t| {
            progress.add(d, t)
        })
        .await?
    };
    progress.finish();
    // Post-fetch assertion: every fetched component's binaries must
    // actually be present in the dest that was just installed/reused.
    // (ensure_cached self-heals via required_files; this guards the
    // reporting path below against silently emitting nulls.)
    for f in &fetched {
        let comp = Component::parse(&f.component)?;
        let one = locate_in_dest(&f.cache_dir, comp, ctx.target);
        let present = match comp {
            Component::Qemu => one.qemu_system.is_some() && one.qemu_img.is_some(),
            Component::Wimlib => one.wimlib_imagex.is_some(),
            Component::VirtioWin => one.virtio_iso.is_some(),
        };
        if !present {
            return Err(Error::io(format!(
                "fetch of {} {} succeeded but its expected binaries are missing under {}; cache tree is incomplete",
                f.component,
                f.tag,
                f.cache_dir.display()
            ))
            .into());
        }
    }
    // Path reporting: a --pin fetch installs a TAG that may differ
    // from the lockfile's, so resolve `paths` from the fetched
    // cache dirs — never through the (stale) lockfile.
    let located = if pin.is_some() {
        let mut merged = LocatedPaths::default();
        for f in &fetched {
            let comp = Component::parse(&f.component)?;
            let one = locate_in_dest(&f.cache_dir, comp, ctx.target);
            if merged.qemu_system.is_none() {
                merged.qemu_system = one.qemu_system;
            }
            if merged.qemu_img.is_none() {
                merged.qemu_img = one.qemu_img;
            }
            if merged.wimlib_imagex.is_none() {
                merged.wimlib_imagex = one.wimlib_imagex;
            }
            if merged.virtio_iso.is_none() {
                merged.virtio_iso = one.virtio_iso;
            }
        }
        merged
    } else {
        let lock = ctx.load_lock(&root).ok();
        locate_paths(&root, ctx.target, lock.as_ref())
    };
    let artifacts: Vec<serde_json::Value> = fetched
        .iter()
        .map(|f| {
            serde_json::json!({
                "component": f.component, "tag": f.tag, "target": f.target,
                "file": f.file, "url": f.url, "size": f.size, "sha256": f.sha256,
                "cache_dir": f.cache_dir.to_string_lossy(),
                "extracted": f.extracted, "already_cached": f.already_cached,
            })
        })
        .collect();
    let v = serde_json::json!({ "artifacts": artifacts, "paths": located.to_json() });
    if ctx.json {
        print_json(ctx, &v);
    } else {
        for f in &fetched {
            println!(
                "{} {} {} -> {} ({})",
                f.component,
                f.tag,
                f.file,
                f.cache_dir.display(),
                if f.already_cached {
                    "cached"
                } else {
                    "downloaded"
                }
            );
        }
        for (k, p) in [
            ("qemu_system", &located.qemu_system),
            ("qemu_img", &located.qemu_img),
            ("wimlib_imagex", &located.wimlib_imagex),
            ("virtio_iso", &located.virtio_iso),
        ] {
            if let Some(p) = p {
                println!("{k}: {}", p.display());
            }
        }
    }
    Ok(())
}

async fn cmd_verify(
    ctx: &Ctx,
    component: Option<Component>,
    pin: Option<String>,
    all_targets: bool,
) -> FResult<()> {
    if ctx.locked && pin.is_some() {
        return Err(usage("--pin cannot be combined with --locked"));
    }
    let (root, _src) = ctx.cache_root()?;
    let report: VerifyReport = if let Some(pin) = &pin {
        let Some(comp) = component else {
            return Err(usage("verify --pin needs a component"));
        };
        let client = ctx.client(&root)?;
        verify_live_pin(ctx, &client, &root, comp, pin).await?
    } else {
        // Effective lock: explicit, else cache lockfile, else embedded.
        let lock = ctx.load_lock(&root)?;
        let mut report = verify_locked(&lock, &root, ctx.target, all_targets).await;
        if let Some(comp) = component {
            report.checks.retain(|c| c.component == comp.as_str());
            report.ok = report
                .checks
                .iter()
                .all(|c| c.status == "ok" || (!c.required && c.status == "not-cached"))
                && report.preflight.iter().all(|p| p.ok);
        }
        report
    };
    let ok = report.ok;
    if ctx.json {
        print_json(
            ctx,
            &serde_json::to_value(&report).unwrap_or(serde_json::Value::Null),
        );
    } else {
        for c in &report.checks {
            println!(
                "[{}] {} {} {} {}",
                c.status, c.component, c.tag, c.target, c.detail
            );
        }
        for p in &report.preflight {
            println!(
                "[preflight] {} {} ({})",
                p.name,
                p.detail,
                if p.ok { "ok" } else { "FAILED" }
            );
        }
        println!("{}", if ok { "verify: ok" } else { "verify: FAILED" });
    }
    if ok {
        Ok(())
    } else {
        Err(Error::verification("verification failed (see report above)").into())
    }
}

async fn verify_live_pin(
    ctx: &Ctx,
    client: &GithubClient,
    root: &CacheRoot,
    comp: Component,
    pin: &str,
) -> FResult<VerifyReport> {
    let (release, artifact) = resolve_live(client, comp, pin, ctx.target).await?;
    let dest = dest_dir(root, comp, &release.tag_name, ctx.target);
    // Same strict bar as locked verify: archive/ISO hash + provenance
    // marker + extracted binaries for this target.
    let (status, detail) = match &artifact.sha256 {
        None => (
            "checksum-mismatch".to_string(),
            "resolved artifact has no checksum to verify against".to_string(),
        ),
        Some(expected) => {
            let (s, d) =
                verify_cached_artifact_at(&dest, comp, ctx.target, &artifact.asset, expected).await;
            (s.to_string(), d)
        }
    };
    let required = status == "ok" || status == "checksum-mismatch" || status == "missing";
    let ok = status == "ok";
    Ok(VerifyReport {
        ok,
        target: ctx.target.as_str().to_string(),
        all_targets: false,
        checks: vec![VerifyCheck {
            component: comp.as_str().into(),
            tag: release.tag_name.clone(),
            target: ctx.target.as_str().into(),
            file: artifact.asset.clone(),
            status,
            required,
            detail,
        }],
        preflight: vec![glibc_preflight(ctx.target)],
    })
}

async fn cmd_lock(
    ctx: &Ctx,
    update: bool,
    component: Option<Component>,
    pin: Option<String>,
) -> FResult<()> {
    if !update {
        if pin.is_some() {
            return Err(usage("--pin needs --update"));
        }
        let lock = ctx.load_lock_offline()?;
        let v = serde_json::to_value(&lock).unwrap_or(serde_json::Value::Null);
        if ctx.json {
            print_json(ctx, &v);
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&lock).unwrap_or_default()
            );
        }
        return Ok(());
    }
    let (root, _src) = ctx.cache_root()?;
    let updates: Vec<(Component, Option<String>)> = match component {
        Some(comp) => vec![(comp, pin)],
        None => {
            if pin.is_some() {
                return Err(usage(
                    "--pin without a component is ambiguous across streams; name the component",
                ));
            }
            Component::all().iter().map(|c| (*c, None)).collect()
        }
    };
    // Seed from the effective lock so unmentioned components and
    // sideload entries carry over. A not-yet-existing write target
    // (e.g. a fresh `--lockfile <path>` being bootstrapped) must not
    // fail the strict explicit-load: seed from the embedded pins for
    // a partial update, or from nothing when every component is
    // being (re)pinned anyway.
    let updating_all = component.is_none();
    let existing = if ctx.lockfile_file_exists(&root) {
        Some(ctx.load_lock(&root)?)
    } else if updating_all {
        None
    } else {
        Some(Lockfile::parse_str(EMBEDDED_LAB_QEMU_LOCKFILE)?)
    };
    let client = ctx.client(&root)?;
    let mut progress = ProgressPrinter::new(ctx.quiet);
    let lock = update_lock(&client, existing, &updates, &mut |d, t| progress.add(d, t)).await?;
    progress.finish();
    lock.save(&ctx.lockfile_path(&root))?;
    if ctx.json {
        print_json(
            ctx,
            &serde_json::to_value(&lock).unwrap_or(serde_json::Value::Null),
        );
    } else {
        for (comp, _) in &updates {
            if let Ok(tag) = component_tag(&lock, *comp) {
                println!("updated {} -> {}", comp.as_str(), tag);
            }
        }
        eprintln!("wrote {}", ctx.lockfile_path(&root).display());
    }
    Ok(())
}

/// `list`: live release listing (the one profile command that always
/// needs the API). `--locked` is meaningless here — locked resolution
/// reads pins, it never enumerates releases — so reject it as usage.
async fn cmd_list(ctx: &Ctx, component: Option<Component>, limit: Option<usize>) -> FResult<()> {
    if ctx.locked {
        return Err(usage(
            "--locked cannot be combined with list: listing releases requires the GitHub API",
        ));
    }
    let (root, _src) = ctx.cache_root()?;
    let client = ctx.client(&root)?;
    let releases = list_live_releases(&client, component).await?;
    print_releases(ctx, RELEASE_REPO, &releases, limit, true);
    Ok(())
}

/// Shared `list` rendering:
/// - `--json`: `{"repo", "releases": [{tag, name, published_at,
///   created_at, draft, prerelease, assets: [{name, size, url,
///   sha256}]}]}`
/// - Human: one block per release, newest first. Profile `list`
///   (`group_by_stream`) groups blocks by tag stream (qemu,
///   wimlib, virtio-win, then other; headers only when more than
///   one group is shown); `gh list` renders one flat group and
///   never applies the profile stream heuristics.
/// - Block: tag/date/flags line, optional `name:` line, then one
///   name-sorted line per asset with its SHA-256 and size.
/// - `limit` truncates after the caller's newest-first sort,
///   before grouping; `None` = all.
fn print_releases(
    ctx: &Ctx,
    repo: &str,
    releases: &[Release],
    limit: Option<usize>,
    group_by_stream: bool,
) {
    let shown: Vec<&Release> = releases.iter().take(limit.unwrap_or(usize::MAX)).collect();
    if ctx.json {
        let v = serde_json::json!({
            "repo": repo,
            "releases": shown
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "tag": r.tag_name,
                        "name": r.name,
                        "published_at": r.published_at,
                        "created_at": r.created_at,
                        "draft": r.draft,
                        "prerelease": r.prerelease,
                        "assets": r.assets.iter().map(|a| serde_json::json!({
                            "name": a.name,
                            "size": a.size,
                            "url": a.browser_download_url,
                            "sha256": a.api_sha256(),
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
        });
        print_json(ctx, &v);
        return;
    }
    if shown.is_empty() {
        eprintln!("no releases found for {repo}");
        return;
    }
    // Profile `list` only: stable partition of the newest-first
    // `shown` list into stream groups (limit already applied, so
    // `--limit` still means newest overall); order within a group
    // stays newest first. `gh list` passes `group_by_stream = false`
    // and renders `shown` flat, in the caller's newest-first order,
    // with no lab-qemu-portable stream heuristics.
    let mut groups: Vec<(String, Vec<&Release>)> = Vec::new();
    if group_by_stream {
        for comp in Component::all() {
            let members: Vec<&Release> = shown
                .iter()
                .copied()
                .filter(|r| r.tag_name.starts_with(comp.stream_prefix()))
                .collect();
            if !members.is_empty() {
                groups.push((
                    format!("{} ({}*)", comp.as_str(), comp.stream_prefix()),
                    members,
                ));
            }
        }
        let other: Vec<&Release> = shown
            .iter()
            .copied()
            .filter(|r| {
                !Component::all()
                    .iter()
                    .any(|c| r.tag_name.starts_with(c.stream_prefix()))
            })
            .collect();
        if !other.is_empty() {
            groups.push(("other".to_string(), other));
        }
    } else {
        groups.push((String::new(), shown.clone()));
    }
    let show_headers = groups.len() > 1;
    for (gi, (label, members)) in groups.iter().enumerate() {
        if show_headers {
            if gi > 0 {
                println!();
            }
            println!("{label}:");
        }
        for (ri, r) in members.iter().enumerate() {
            if ri > 0 {
                println!();
            }
            let mut flags = String::new();
            if r.draft {
                flags.push_str(" [draft]");
            }
            if r.prerelease {
                flags.push_str(" [prerelease]");
            }
            let when = r.published_at.as_deref().unwrap_or("-");
            println!("{}  {}{}", r.tag_name, when, flags);
            if let Some(name) = r.name.as_deref().filter(|n| !n.is_empty()) {
                println!("  name: {name}");
            }
            if r.assets.is_empty() {
                println!("  (no assets)");
            } else {
                let mut assets: Vec<_> = r.assets.iter().collect();
                assets.sort_by(|a, b| a.name.cmp(&b.name));
                for a in assets {
                    let sha = a.api_sha256().unwrap_or_else(|| "<none>".to_string());
                    println!("  {}  sha256:{}  {}", a.name, sha, fmt_size(a.size));
                }
            }
        }
    }
}

async fn cmd_paths(ctx: &Ctx, component: Option<Component>) -> FResult<()> {
    let (root, _src) = ctx.cache_root()?;
    // Local lock only: with the embedded lock, tag-scoped lookup would
    // miss caches fetched at other tags (--pin); scanning finds any.
    // An explicit `--lockfile` (or an existing cache lockfile) is
    // strict here too: a missing/corrupt named file fails closed
    // instead of silently falling back to an unscoped scan.
    let lock = if ctx.explicit_lockfile.is_some() || ctx.lockfile_file_exists(&root) {
        Some(ctx.load_lock(&root)?)
    } else {
        None
    };
    let located = locate_paths(&root, ctx.target, lock.as_ref());
    let wanted: Vec<(&str, &Option<PathBuf>)> = match component {
        Some(Component::Qemu) => vec![
            ("qemu_system", &located.qemu_system),
            ("qemu_img", &located.qemu_img),
        ],
        Some(Component::Wimlib) => vec![("wimlib_imagex", &located.wimlib_imagex)],
        Some(Component::VirtioWin) => vec![("virtio_iso", &located.virtio_iso)],
        None => vec![
            ("qemu_system", &located.qemu_system),
            ("qemu_img", &located.qemu_img),
            ("wimlib_imagex", &located.wimlib_imagex),
            ("virtio_iso", &located.virtio_iso),
        ],
    };
    let missing: Vec<&str> = wanted
        .iter()
        .filter(|(_, p)| p.is_none())
        .map(|(k, _)| *k)
        .collect();
    if ctx.json {
        let mut obj = serde_json::Map::new();
        for (k, p) in &wanted {
            obj.insert(
                k.to_string(),
                serde_json::Value::String(
                    p.as_ref()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                ),
            );
            if p.is_none() {
                obj.insert(k.to_string(), serde_json::Value::Null);
            }
        }
        print_json(ctx, &serde_json::Value::Object(obj));
    } else {
        for (k, p) in &wanted {
            match p {
                Some(path) => println!("{k}: {}", path.display()),
                None => println!("{k}: <missing>"),
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        // Bare `fetch` installs qemu only, so the hint must match what
        // actually closes the gap: `--all` when wimlib/virtio-win are
        // among the missing, the single component otherwise.
        let hint = match component {
            Some(c) => format!("lab-qemu-resolver fetch {}", c.as_str()),
            None if missing.contains(&"wimlib_imagex") || missing.contains(&"virtio_iso") => {
                "lab-qemu-resolver fetch --all".to_string()
            }
            None => "lab-qemu-resolver fetch".to_string(),
        };
        Err(Error::io(format!(
            "cached binaries missing: {} (run `{hint}`)",
            missing.join(", ")
        ))
        .into())
    }
}

async fn cmd_gh(ctx: &Ctx, cmd: GhCommand) -> FResult<()> {
    match cmd {
        GhCommand::List { repo, limit } => {
            if ctx.locked {
                return Err(usage(
                    "--locked cannot be combined with gh list: listing releases requires the GitHub API",
                ));
            }
            let repo = Repo::parse(&repo)?;
            let (root, _src) = ctx.cache_root()?;
            let client = ctx.client(&root)?;
            let releases = filter_releases(client.list_releases(&repo).await?, None);
            print_releases(ctx, &repo.full_name(), &releases, limit, false);
            Ok(())
        }
        GhCommand::Resolve { spec, asset } => {
            let Some(asset) = asset else {
                return Err(usage("gh resolve needs --asset <pattern>"));
            };
            let (repo, ref_str) = parse_gh_spec(&spec)?;
            let selector = selector_from(&asset);
            let artifact = if ctx.locked {
                // Locked resolution reads only the lockfile: no client,
                // and an explicit --lockfile skips cache discovery.
                let lock = ctx.load_lock_offline()?;
                gh_locked_from_lock(ctx, &lock, &repo, &ref_str, &selector)?
            } else {
                let (root, _src) = ctx.cache_root()?;
                let client = ctx.client(&root)?;
                let resolved =
                    gh_resolve_with_ref(ctx, &client, &repo, &ref_str, &selector).await?;
                resolved
            };
            let v = serde_json::json!({
                "repo": artifact.repo, "tag": artifact.tag, "asset": artifact.asset,
                "file": artifact.asset, "url": artifact.url, "size": artifact.size,
                "sha256": artifact.sha256,
                "checksum_source": artifact.checksum_source.map(|s| s.as_str()),
            });
            if ctx.json {
                print_json(ctx, &v);
            } else {
                println!("{}@{}", artifact.repo, artifact.tag);
                println!("  asset:  {}", artifact.asset);
                println!("  url:    {}", artifact.url);
                println!(
                    "  sha256: {}",
                    artifact.sha256.as_deref().unwrap_or("<none>")
                );
            }
            Ok(())
        }
        GhCommand::Fetch {
            spec,
            asset_pos,
            asset,
        } => {
            let pattern = match (asset_pos, asset) {
                (Some(a), Some(b)) if a != b => {
                    return Err(usage("asset given both positionally and via --asset"));
                }
                (Some(a), _) => a,
                (None, Some(b)) => b,
                (None, None) => {
                    return Err(usage(
                        "gh fetch needs an asset name (positional or --asset <pattern>)",
                    ))
                }
            };
            let (root, _src) = ctx.cache_root()?;
            let (repo, ref_str) = parse_gh_spec(&spec)?;
            let selector = selector_from(&pattern);
            let mut progress = ProgressPrinter::new(ctx.quiet);

            let (artifact, expected_sha, was_locked) = if ctx.locked {
                let lock = ctx.load_lock(&root)?;
                let art = gh_locked_from_lock(ctx, &lock, &repo, &ref_str, &selector)?;
                let sha = art.sha256.clone();
                (art, sha, true)
            } else {
                let client = ctx.client(&root)?;
                let resolved =
                    gh_resolve_with_ref(ctx, &client, &repo, &ref_str, &selector).await?;
                let sha = resolved.sha256.clone();
                (resolved, sha, false)
            };
            let client = ctx.client(&root)?;
            let dest = gh_dest_dir(&root, &repo, &artifact.tag, &artifact.asset);
            // No leaf ensure_dir (see profile fetch): ensure_cached
            // creates the parent and installs via rename onto dest.
            let mut req = EnsureRequest::new(artifact.clone(), dest.clone());
            req.expected_sha256 = expected_sha.clone();
            let mut progress_fn = |d: u64, t: u64| progress.add(d, t);
            req.progress = Some(&mut progress_fn);
            let fetched = ensure_cached(&client, req).await?;
            progress.finish();
            let materialized = if fetched.extracted {
                dest.clone()
            } else {
                dest.join(&artifact.asset)
            };
            // Record into an existing lockfile's entries
            // (automatic on unlocked fetch; errors propagate — a failed
            // record must never be silently swallowed). No cross-process
            // lock: Lockfile::save is atomic (tempfile + rename), and
            // concurrent lockfile writers in one working directory
            // are user error (see the note at merge_component).
            if !was_locked && ctx.lockfile_file_exists(&root) {
                if let Some(sha) = &fetched.sha256 {
                    let mut lock = ctx.load_lock(&root)?;
                    if let Some(conflict) = gh_record_conflict(&lock, &artifact) {
                        return Err(Error::resolution(conflict).into());
                    }
                    lock.put(LockEntry {
                        repo: artifact.repo.clone(),
                        tag: artifact.tag.clone(),
                        asset: artifact.asset.clone(),
                        url: artifact.url.clone(),
                        size: artifact.size,
                        sha256: sha.clone(),
                    });
                    lock.save(&ctx.lockfile_path(&root))?;
                }
            }
            let v = serde_json::json!({
                "repo": artifact.repo, "tag": artifact.tag, "asset": artifact.asset,
                "file": artifact.asset, "url": artifact.url, "size": artifact.size,
                "sha256": fetched.sha256, "cache_dir": dest.to_string_lossy(),
                "path": materialized.to_string_lossy(),
                "extracted": fetched.extracted, "already_cached": fetched.already_cached,
            });
            if ctx.json {
                print_json(ctx, &v);
            } else {
                println!(
                    "{}@{} {} -> {} ({})",
                    artifact.repo,
                    artifact.tag,
                    artifact.asset,
                    materialized.display(),
                    if fetched.already_cached {
                        "cached"
                    } else {
                        "downloaded"
                    }
                );
            }
            Ok(())
        }
    }
}

async fn gh_resolve_with_ref(
    _ctx: &Ctx,
    client: &GithubClient,
    repo: &github_release_resolver::Repo,
    ref_str: &str,
    selector: &AssetSelector,
) -> FResult<github_release_resolver::Artifact> {
    let _ = (_ctx,);
    let resolved = gh_resolve(client, repo, ref_str, selector).await?;
    Ok(resolved.artifact)
}

/// Collision rule for auto-recording a `gh fetch` into the shared
/// lockfile entries: an artifact from this repo whose tag is in a
/// profile stream and whose asset matches that component's selector
/// would enter the profile's namespace. Recording it at a tag other
/// than the component's pinned tag would split the stream across two
/// tags and break every locked profile command, so refuse and point
/// at `lock --update`. Same-tag completions and non-stream assets
/// record freely.
fn gh_record_conflict(
    lock: &Lockfile,
    artifact: &github_release_resolver::Artifact,
) -> Option<String> {
    if artifact.repo != RELEASE_REPO {
        return None;
    }
    for component in Component::all() {
        if !artifact.tag.starts_with(component.stream_prefix()) {
            continue;
        }
        let targets: Vec<HostTarget> = if component == Component::VirtioWin {
            vec![HostTarget::LinuxX86_64]
        } else {
            component.supported_targets().to_vec()
        };
        let matches_component_asset = targets
            .iter()
            .filter_map(|t| asset_pattern(component, *t))
            .any(|p| github_release_resolver::glob_match(p, &artifact.asset));
        if !matches_component_asset {
            continue;
        }
        return match component_tag(lock, component) {
            Ok(pinned) if pinned == artifact.tag => None,
            Ok(pinned) => Some(format!(
                "refusing to record {}@{} ({}) in the lockfile: it matches the {} stream already pinned at {}; use `lab-qemu-resolver lock --update {}` to change profile pins",
                artifact.repo,
                artifact.tag,
                artifact.asset,
                component.as_str(),
                pinned,
                component.as_str()
            )),
            Err(_) => {
                let has_stream_entries = lock.entries.values().any(|e| {
                    e.repo == RELEASE_REPO && e.tag.starts_with(component.stream_prefix())
                });
                if has_stream_entries {
                    Some(format!(
                        "refusing to record {}@{} ({}) in the lockfile: the {} stream already has entries at differing tags; use `lab-qemu-resolver lock --update {}` to repair profile pins",
                        artifact.repo,
                        artifact.tag,
                        artifact.asset,
                        component.as_str(),
                        component.as_str()
                    ))
                } else {
                    None
                }
            }
        };
    }
    None
}

fn gh_locked_from_lock(
    _ctx: &Ctx,
    lock: &Lockfile,
    repo: &github_release_resolver::Repo,
    tag: &str,
    selector: &AssetSelector,
) -> FResult<github_release_resolver::Artifact> {
    // Exact entry first (asset may be given exactly), then a unique
    // selector match among entries for this repo+tag.
    if let AssetSelector::Exact(name) = selector {
        if let Ok(a) = gh_locked_artifact(lock, repo, tag, name) {
            return Ok(a);
        }
    }
    let matches: Vec<&LockEntry> = lock
        .entries
        .values()
        .filter(|e| e.repo == repo.full_name() && e.tag == tag && selector.matches(&e.asset))
        .collect();
    match matches.len() {
        1 => Ok(matches[0].artifact()),
        0 => Err(Error::resolution(format!(
            "lockfile has no entry for {}@{tag} matching {:?} (fail closed)",
            repo.full_name(),
            selector.pattern()
        ))
        .into()),
        _ => Err(Error::resolution(format!(
            "lockfile entries for {}@{tag} ambiguously match {:?}",
            repo.full_name(),
            selector.pattern()
        ))
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_record_conflict_guards_profile_streams() {
        let mut lock = Lockfile::new();
        lock.put(LockEntry {
            repo: RELEASE_REPO.into(),
            tag: "qemu-v11.1.4-77".into(),
            asset: "qemu-portable-linux-x86_64-11.1.4.tar.xz".into(),
            url: "https://example.invalid/x.tar.xz".into(),
            size: 1,
            sha256: "a".repeat(64),
        });
        let art = |repo: &str, tag: &str, asset: &str| github_release_resolver::Artifact {
            repo: repo.into(),
            tag: tag.into(),
            asset: asset.into(),
            url: "https://example.invalid/x".into(),
            size: 1,
            sha256: None,
            checksum_source: None,
        };
        // Different qemu stream tag: would split the stream — conflict.
        assert!(gh_record_conflict(
            &lock,
            &art(
                RELEASE_REPO,
                "qemu-v11.1.5-1",
                "qemu-portable-linux-x86_64-11.1.5.tar.xz"
            )
        )
        .is_some());
        // Same pinned tag, another target's asset: records freely.
        assert!(gh_record_conflict(
            &lock,
            &art(
                RELEASE_REPO,
                "qemu-v11.1.4-77",
                "qemu-portable-macos-arm64-11.1.4.tar.gz"
            )
        )
        .is_none());
        // Other repo: never a profile-stream conflict.
        assert!(gh_record_conflict(
            &lock,
            &art("PowerShell/Win32-OpenSSH", "qemu-v9", "OpenSSH-Win64.zip")
        )
        .is_none());
        // Same repo + stream tag, but a non-component asset: free.
        assert!(
            gh_record_conflict(&lock, &art(RELEASE_REPO, "qemu-v11.1.5-1", "notes.txt")).is_none()
        );
    }

    /// `EMBEDDED_LAB_QEMU_LOCKFILE` must parse/validate and cover every supported
    /// target of every component, so the embedded fallback is
    /// complete by construction.
    #[test]
    fn embedded_lab_qemu_lockfile_covers_every_supported_target() {
        let lock = Lockfile::parse_str(EMBEDDED_LAB_QEMU_LOCKFILE).unwrap();
        for component in Component::all() {
            component_tag(&lock, component).unwrap();
            if component == Component::VirtioWin {
                locked_entry(&lock, component, HostTarget::LinuxX86_64).unwrap();
            } else {
                for target in component.supported_targets() {
                    locked_entry(&lock, component, *target).unwrap();
                }
            }
        }
    }
}

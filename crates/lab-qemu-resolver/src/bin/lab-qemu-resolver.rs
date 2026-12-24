//! `lab-qemu-resolver` CLI: profile commands for the lab-qemu-portable
//! streams (`resolve`, `fetch`, `verify`, `lock`, `paths`) plus a generic
//! `gh` passthrough for sideloading any GitHub release asset with the
//! same machinery.
//!
//! Exit codes: `0` ok, `2` usage, `3` resolution, `4` download,
//! `5` verification, `6` extraction, `7` io/cache.

use cache_manager::CacheRoot;
use clap::{Parser, Subcommand};
use github_release_resolver::{
    ensure_cached, AssetSelector, EnsureRequest, Error, ErrorKind, GithubClient,
};
use lab_qemu_resolver::{
    announce_cache, dest_dir, fetch_live, fetch_locked, gh_dest_dir, gh_locked_artifact,
    gh_resolve, glibc_preflight, locate_in_dest, locate_paths, parse_gh_spec, resolve_cache_root,
    resolve_live, update_lock, verify_cached_artifact_at, verify_locked, Component, GithubEntry,
    HostTarget, LocatedPaths, Lockfile, VerifyCheck, VerifyReport, LOCKFILE_NAME,
};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(name = "lab-qemu-resolver", version, about = "lab-qemu-portable resolver (QEMU / wimlib / virtio-win), lockfile-first, plus a generic `gh` passthrough", long_about = None)]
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
    #[arg(long, global = true, value_name = "DIR")]
    cache_dir: Option<PathBuf>,
    /// Host platform override, e.g. `linux-x86_64`, `macos-arm64`,
    /// `windows-x86_64` (default: current host).
    #[arg(long, global = true, value_name = "OS-ARCH")]
    target: Option<String>,
    /// Lockfile path (default: $LAB_QEMU_LOCKFILE or ./lab-qemu.lock.json).
    #[arg(long, global = true, value_name = "PATH")]
    lockfile: Option<PathBuf>,
    /// GitHub token (default: $GITHUB_TOKEN, then $GH_TOKEN).
    #[arg(long, global = true, value_name = "PAT")]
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
    /// Resolve (unless locked) + download + verify + cache + extract.
    /// virtio-win caches the ISO file only.
    Fetch {
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        #[arg(long)]
        pin: Option<String>,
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
    /// Read lab-qemu.lock.json, or regenerate it with --update.
    Lock {
        #[arg(long)]
        update: bool,
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
        #[arg(long)]
        pin: Option<String>,
    },
    /// Locate already-cached binaries (never downloads).
    Paths {
        component: Option<String>,
        #[arg(long = "component")]
        component_flag: Option<String>,
    },
    /// Generic GitHub passthrough (any repo, same machinery).
    Gh {
        #[command(subcommand)]
        cmd: GhCommand,
    },
}

#[derive(Subcommand, Debug)]
enum GhCommand {
    /// Resolve owner/repo@<ref> with an asset pattern.
    Resolve {
        /// e.g. PowerShell/Win32-OpenSSH@10.0.0.0p2-Preview
        spec: String,
        #[arg(long, value_name = "PATTERN")]
        asset: Option<String>,
    },
    /// Fetch owner/repo@<ref> asset into gh/<owner>/<repo>/<tag>/<asset>/.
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

struct Ctx {
    json: bool,
    quiet: bool,
    locked: bool,
    explicit_cache: Option<PathBuf>,
    lockfile_path: PathBuf,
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
    fn lockfile_exists(&self) -> bool {
        self.lockfile_path.is_file()
    }
    fn load_lock(&self) -> FResult<Lockfile> {
        Ok(Lockfile::load(&self.lockfile_path)?)
    }
    /// Locked is explicit, or implicit whenever a lockfile is present and
    /// no live pin was given.
    fn locked_effective(&self, pin_given: bool) -> bool {
        self.locked || (!pin_given && self.lockfile_exists())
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

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    match run(cli).await {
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

async fn run(cli: Cli) -> FResult<()> {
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
    let lockfile_path = cli
        .lockfile
        .clone()
        .or_else(|| {
            std::env::var("LAB_QEMU_LOCKFILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from(LOCKFILE_NAME));
    let ctx = Ctx {
        json: cli.json,
        quiet: cli.quiet,
        locked: cli.locked,
        explicit_cache: cli.cache_dir.clone(),
        lockfile_path: lockfile_path.clone(),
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
        } => cmd_fetch(&ctx, merge_component(component, component_flag)?, pin).await,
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
                // locked resolution below must not touch cache discovery.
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
            } else if ctx.locked_effective(false) {
                let lock = ctx.load_lock()?;
                let locked = lock.artifact(comp, ctx.target)?;
                let tag = lock.tag(comp)?.to_string();
                let v = serde_json::json!({
                    "component": comp.as_str(), "repo": lock.repo, "tag": tag,
                    "target": ctx.target.as_str(), "file": locked.file, "asset": locked.file,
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
            } else {
                Err(usage(
                    "resolve needs --pin <pin>, or a lockfile for locked resolution",
                ))
            }
        }
        None => {
            if pin.is_some() {
                return Err(usage("--pin needs a component"));
            }
            if !ctx.locked_effective(false) {
                return Err(usage(
                    "resolve (all components) needs a lockfile; pass a component and --pin for a live lookup",
                ));
            }
            let lock = ctx.load_lock()?;
            let mut artifacts = Vec::new();
            for comp in Component::all() {
                let locked = lock.artifact(comp, ctx.target)?;
                let tag = lock.tag(comp)?.to_string();
                artifacts.push(serde_json::json!({
                    "component": comp.as_str(), "repo": lock.repo, "tag": tag,
                    "target": ctx.target.as_str(), "file": locked.file, "asset": locked.file,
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

async fn cmd_fetch(ctx: &Ctx, component: Option<Component>, pin: Option<String>) -> FResult<()> {
    if ctx.locked && pin.is_some() {
        return Err(usage("--pin cannot be combined with --locked"));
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
    } else if ctx.locked_effective(false) {
        let lock = ctx.load_lock()?;
        let comps: Vec<Component> = match component {
            Some(c) => vec![c],
            None => Component::all().to_vec(),
        };
        let client = ctx.client(&root)?;
        fetch_locked(&client, &lock, &root, &comps, ctx.target, &mut |d, t| {
            progress.add(d, t)
        })
        .await?
    } else {
        return Err(Error::resolution(
            "no lockfile found for a locked fetch; pass --pin <pin> for a live fetch or create one with `lock --update`",
        )
        .into());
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
        let lock = ctx.load_lock().ok();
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
        if !ctx.locked_effective(false) && !ctx.lockfile_exists() {
            return Err(Error::resolution(
                "verify needs a lockfile (or --pin <pin> with a component)".to_string(),
            )
            .into());
        }
        let lock = ctx.load_lock()?;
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
        let lock = ctx.load_lock()?;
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
    let existing = if ctx.lockfile_exists() {
        Some(ctx.load_lock()?)
    } else {
        None
    };
    let client = ctx.client(&root)?;
    let mut progress = ProgressPrinter::new(ctx.quiet);
    let lock = update_lock(&client, existing, &updates, &mut |d, t| progress.add(d, t)).await?;
    progress.finish();
    lock.save(&ctx.lockfile_path)?;
    if ctx.json {
        print_json(
            ctx,
            &serde_json::to_value(&lock).unwrap_or(serde_json::Value::Null),
        );
    } else {
        for (comp, _) in &updates {
            if let Some(c) = lock.components.get(comp.as_str()) {
                println!("updated {} -> {}", comp.as_str(), c.tag);
            }
        }
        eprintln!("wrote {}", ctx.lockfile_path.display());
    }
    Ok(())
}

async fn cmd_paths(ctx: &Ctx, component: Option<Component>) -> FResult<()> {
    let (root, _src) = ctx.cache_root()?;
    let lock = ctx.load_lock().ok();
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
        Err(Error::io(format!(
            "cached binaries missing: {} (run `lab-qemu-resolver fetch --locked`)",
            missing.join(", ")
        ))
        .into())
    }
}

async fn cmd_gh(ctx: &Ctx, cmd: GhCommand) -> FResult<()> {
    match cmd {
        GhCommand::Resolve { spec, asset } => {
            let Some(asset) = asset else {
                return Err(usage("gh resolve needs --asset <pattern>"));
            };
            let (repo, ref_str) = parse_gh_spec(&spec)?;
            let selector = selector_from(&asset);
            let artifact = if ctx.locked {
                // Locked resolution reads only the lockfile: no cache
                // discovery, no client.
                let lock = ctx.load_lock()?;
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
                let lock = ctx.load_lock()?;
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
            // Record into an existing lockfile's `github` section
            // (automatic on unlocked fetch; errors propagate — a failed
            // record must never be silently swallowed). No cross-process
            // lock: Lockfile::save is atomic (tempfile + rename), and
            // concurrent lockfile writers in one working directory
            // are user error (see the note at merge_component).
            if !was_locked && ctx.lockfile_exists() {
                if let Some(sha) = &fetched.sha256 {
                    let mut lock = ctx.load_lock()?;
                    lock.record_github(GithubEntry {
                        repo: artifact.repo.clone(),
                        tag: artifact.tag.clone(),
                        asset: artifact.asset.clone(),
                        url: artifact.url.clone(),
                        size: artifact.size,
                        sha256: sha.clone(),
                    });
                    lock.save(&ctx.lockfile_path)?;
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
    let matches: Vec<&GithubEntry> = lock
        .github
        .values()
        .filter(|e| e.repo == repo.full_name() && e.tag == tag && selector.matches(&e.asset))
        .collect();
    match matches.len() {
        1 => {
            let e = matches[0];
            Ok(github_release_resolver::Artifact {
                repo: e.repo.clone(),
                tag: e.tag.clone(),
                asset: e.asset.clone(),
                url: e.url.clone(),
                size: e.size,
                sha256: Some(e.sha256.clone()),
                checksum_source: Some(github_release_resolver::ChecksumSource::Lock),
            })
        }
        0 => Err(Error::resolution(format!(
            "lockfile has no github entry for {}@{tag} matching {:?} (fail closed)",
            repo.full_name(),
            selector.pattern()
        ))
        .into()),
        _ => Err(Error::resolution(format!(
            "lockfile github entries for {}@{tag} ambiguously match {:?}",
            repo.full_name(),
            selector.pattern()
        ))
        .into()),
    }
}

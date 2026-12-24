# lab-qemu-resolver

Profile CLI + library for [lab-qemu-portable](https://github.com/jzombie/lab-qemu-portable):
resolve, download, SHA-256-verify, cache, and extract QEMU / wimlib /
virtio-win with a committed lockfile as the trust root — plus a generic
`gh` passthrough for arbitrary GitHub releases, built on
[`github-release-resolver`](https://crates.io/crates/github-release-resolver).

## Install

```bash
cargo install lab-qemu-resolver
```

Or as a library: `lab-qemu-resolver = "0.1.0"`.

## Quick start

```bash
# Pin the current tested combination into lab-qemu.lock.json
lab-qemu-resolver lock --update

# Download + verify + extract exactly what the lock pins
lab-qemu-resolver fetch

# Locate cached binaries (never downloads)
lab-qemu-resolver paths --json
# {"qemu_system": "...", "qemu_img": "...", "wimlib_imagex": "...", "virtio_iso": "..."}

# Re-verify the cache against the lock (no network)
lab-qemu-resolver verify --all-targets
```

Commit `lab-qemu.lock.json` to your repo. With a lockfile present,
`fetch` is locked by default: zero GitHub API calls, and any missing
target or checksum mismatch fails closed.

## Commands

| Command | What it does |
|---|---|
| `resolve [COMPONENT]` | Resolve to a concrete artifact; no download |
| `fetch [COMPONENT]` | Resolve (or use lock) + download + verify + cache + extract |
| `verify [COMPONENT]` | Re-hash cached artifacts against the lock |
| `lock [--update]` | Read `lab-qemu.lock.json`, or regenerate it with `--update` |
| `paths` | Print cached binary locations; never downloads |
| `gh resolve <owner/repo@ref>` | Generic passthrough resolve (`--asset <pattern>`) |
| `gh fetch <owner/repo@ref> [ASSET]` | Fetch any release asset; auto-records into the lockfile's `github` section |

Components: `qemu`, `wimlib`, `virtio-win` (positional or `--component`).

## Pinning

- `--pin <tag|series|latest>` — one-off unfrozen fetch (e.g. `--pin qemu-v11.1.4`, `--pin qemu-v11.1`, `--pin latest`). Cannot combine with `--locked`.
- `--locked` — fail closed on the committed lockfile: zero API calls, missing target/checksum = error.
- `lock --update` — (re)pin from live releases; the only step allowed to compute trust-on-first-use hashes.

## Global flags

- `--json` — machine-readable JSON on stdout (progress stays on stderr)
- `--locked`, `--cache-dir <DIR>`, `--target <OS-ARCH>` (e.g. `windows-x86_64` to fetch another platform's build), `--lockfile <PATH>`, `--token <PAT>` (or `$GITHUB_TOKEN` / `$GH_TOKEN`), `-q/--quiet`

Cache root defaults to the OS cache directory (via `cache-manager`);
override with `--cache-dir` or `$LAB_QEMU_CACHE_DIR`. Generic `gh`
fetches land in `<cache>/gh/<owner>/<repo>/<tag>/<asset>/`.

## Exit codes

`2` usage · `3` resolution · `4` network · `5` verification ·
`6` extraction · `7` io

## License

MIT

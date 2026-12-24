# lab-qemu-resolver

Profile CLI + library for [lab-qemu-portable](https://github.com/jzombie/lab-qemu-portable):
resolve, download, SHA-256-verify, cache, and extract QEMU / wimlib /
virtio-win with a lockfile as the trust root — plus a generic `gh`
passthrough for arbitrary GitHub releases, built on
[`github-release-resolver`](https://crates.io/crates/github-release-resolver).

The binary is named **`lab-qemu`** (crate: `lab-qemu-resolver`).

## Install

```bash
cargo install lab-qemu-resolver
```

Or as a library: `lab-qemu-resolver = "0.1.0"`.

## Quick start

No lockfile needed: with none present, the tested pins embedded in the
binary are used — zero GitHub API calls, nothing written to your
working directory.

```bash
lab-qemu fetch                # qemu only (~35 MB), per embedded pins
lab-qemu paths qemu --json    # {"qemu_system": "...", "qemu_img": "..."}
lab-qemu verify qemu
lab-qemu fetch --all          # + wimlib and virtio-win.iso (~950 MB total)
lab-qemu paths --json         # {"qemu_system": "...", "qemu_img": "...", ...}
lab-qemu verify --all-targets
```

## Lockfile

All resolver state lives in the cache root — never the current
directory. Precedence:

1. `--lockfile <path>` / `$LAB_QEMU_LOCKFILE` — e.g. a repo-committed
   lockfile (strict: a missing explicitly-named file is an error).
2. `<cache_root>/lab-qemu.lock.json` — written by `lock --update`,
   updated by `gh fetch` recording.
3. Embedded tested pins: the single `EMBEDDED_LAB_QEMU_LOCKFILE` constant baked
   into the binary (read-only fallback).

```bash
lab-qemu lock --update    # optionally pin your own versions (tier 2)
```

## Commands

| Command | What it does |
|---|---|
| `fetch [COMPONENT]` | Download + verify + cache + extract. Bare `fetch` = qemu only; `--all` = every component |
| `paths [COMPONENT]` | Print cached binary locations; never downloads. Bare `paths` requires all four binaries (use `paths qemu` after a bare `fetch`) |
| `verify [COMPONENT]` | Re-hash cached artifacts against the effective lock. Bare `verify` checks every component (use `verify qemu` after a bare `fetch`) |
| `resolve [COMPONENT]` | Resolve to a concrete artifact; no download |
| `lock [--update]` | Print the effective lock, or (`--update`) write your own pins |
| `gh resolve <owner/repo@ref>` | Generic passthrough resolve (`--asset <pattern>`) |
| `gh fetch <owner/repo@ref> [ASSET]` | Fetch any release asset; auto-records into an existing lockfile's `github` section |

Components: `qemu`, `wimlib`, `virtio-win` (positional or `--component`).

## Pinning

- `--pin <tag|series|latest>` — one-off unfrozen fetch per component (e.g. `--pin qemu-v11.1.4`, `--pin qemu-v11.1`, `--pin latest`). Cannot combine with `--locked`.
- `--locked` — fail closed on the effective lock: zero API calls, missing target/checksum = error.
- `lock --update [--pin …]` — (re)pin from live releases into the tier-2 (or explicit) lockfile; the only step allowed to compute trust-on-first-use hashes.

## Global flags

- `--json` — machine-readable JSON on stdout (progress stays on stderr)
- `--locked`, `-q/--quiet`
- Advanced: `--cache-dir <DIR>`, `--target <OS-ARCH>` (e.g. `windows-x86_64` to fetch another platform's build), `--lockfile <PATH>`, `--token <PAT>` (or `$GITHUB_TOKEN` / `$GH_TOKEN`)

Cache root defaults to the OS cache directory (via `cache-manager`),
or `<workspace>/.cache` inside a Cargo workspace; override with
`--cache-dir` or `$LAB_QEMU_CACHE_DIR`. Generic `gh` fetches land in
`<cache>/gh/<owner>/<repo>/<tag>/<asset>/`.

## Exit codes

`2` usage · `3` resolution · `4` network · `5` verification ·
`6` extraction · `7` io

## License

MIT

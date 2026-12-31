# lab-qemu-resolver

Profile CLI + library for [lab-qemu-portable](https://github.com/jzombie/lab-qemu-portable):
resolve, download, SHA-256-verify, cache, and extract QEMU / wimlib /
virtio-win with a lockfile as the trust root, plus a generic `gh`
passthrough for arbitrary GitHub releases, built on
[`github-release-resolver`](https://crates.io/crates/github-release-resolver).

The binary is **`lab-qemu-resolver`**.

## Install

```bash
cargo install lab-qemu-resolver --version 0.1.0-alpha
```

Or as a library: `lab-qemu-resolver = "0.1.0-alpha"`.

## Quick start

No lockfile needed: with none present, the tested pins embedded in the
binary are used: zero GitHub API calls, nothing written to your
working directory.

```bash
lab-qemu-resolver fetch                # qemu only (~35 MB), per embedded pins
lab-qemu-resolver paths qemu --json    # {"qemu_system": "...", "qemu_img": "..."}
lab-qemu-resolver verify qemu
lab-qemu-resolver fetch --all          # + wimlib and virtio-win.iso (~950 MB total)
lab-qemu-resolver paths --json         # {"qemu_system": "...", "qemu_img": "...", ...}
lab-qemu-resolver verify --all-targets
```

## Lockfile

All resolver state lives in the cache root, never the current
directory. Precedence:

1. `--lockfile <path>` / `$LAB_QEMU_LOCKFILE`: e.g. a repo-committed
   lockfile (strict: a missing explicitly-named file is an error).
2. `<cache_root>/lab-qemu.lock.json`: written by `lock --update`,
   updated by `gh fetch` recording.
3. Embedded tested pins: the single `EMBEDDED_LAB_QEMU_LOCKFILE` constant baked
   into the binary (read-only fallback).

```bash
lab-qemu-resolver lock --update    # optionally pin your own versions (tier 2)
```

## Commands

Generated from the binary itself: the pre-render hook captures
`cargo run -p lab-qemu-resolver -- --help` (and
`gh --help`), so this list is never hand-edited:

```text
$ lab-qemu-resolver --help

lab-qemu-portable profile and CLI on top of github-release-resolver: QEMU / wimlib / virtio-win streams, locked offline fetch, verified cache

Usage: lab-qemu-resolver [OPTIONS] <COMMAND>

Commands:
  fetch    Download + verify + cache + extract. Defaults to qemu only; --all adds wimlib and virtio-win.iso. Locked (zero API calls) unless --pin names a component
  paths    Locate already-cached binaries (never downloads)
  verify   Check cached artifacts against the lock (or a live --pin)
  resolve  Resolve one component+target to a concrete artifact
  lock     Read lab-qemu.lock.json (or the embedded pins), or regenerate a local lockfile with --update
  list     List releases live from GitHub, newest first. No download. With a component, only that stream is shown
  gh       Generic GitHub passthrough (any repo, same machinery)
  help     Print this message or the help of the given subcommand(s)

Options:
      --json
          Machine-readable JSON on stdout (progress/errors stay on stderr)

      --locked
          Fail closed on the committed lockfile (default when a lockfile is present): zero API calls, missing target/checksum = error

      --cache-dir <DIR>
          Cache root override (wins over $LAB_QEMU_CACHE_DIR, workspace discovery, and the OS user cache)

      --target <OS-ARCH>
          Host platform override, e.g. `linux-x86_64`, `macos-arm64`, `windows-x86_64` (default: current host)

      --lockfile <PATH>
          Lockfile path (default: `<cache>/lab-qemu.lock.json`, embedded default pins until `lock --update` writes one; $LAB_QEMU_LOCKFILE also respected)

      --token <PAT>
          GitHub token (default: $GITHUB_TOKEN, then $GH_TOKEN)

  -q, --quiet
          Suppress progress output

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version

$ lab-qemu-resolver gh --help

Generic GitHub passthrough (any repo, same machinery)

Usage: lab-qemu-resolver gh [OPTIONS] <COMMAND>

Commands:
  list     List releases of `owner/repo` live, newest first. No download
  resolve  Resolve `owner/repo@<ref>` with an asset pattern
  fetch    Fetch `owner/repo@<ref>` asset into `gh/<owner>/<repo>/<tag>/<asset>/`
  help     Print this message or the help of the given subcommand(s)

Options:
      --json
          Machine-readable JSON on stdout (progress/errors stay on stderr)

      --locked
          Fail closed on the committed lockfile (default when a lockfile is present): zero API calls, missing target/checksum = error

      --cache-dir <DIR>
          Cache root override (wins over $LAB_QEMU_CACHE_DIR, workspace discovery, and the OS user cache)

      --target <OS-ARCH>
          Host platform override, e.g. `linux-x86_64`, `macos-arm64`, `windows-x86_64` (default: current host)

      --lockfile <PATH>
          Lockfile path (default: `<cache>/lab-qemu.lock.json`, embedded default pins until `lock --update` writes one; $LAB_QEMU_LOCKFILE also respected)

      --token <PAT>
          GitHub token (default: $GITHUB_TOKEN, then $GH_TOKEN)

  -q, --quiet
          Suppress progress output

  -h, --help
          Print help (see a summary with '-h')
```

Components: `qemu`, `wimlib`, `virtio-win` (positional or `--component`).

## Pinning

- `--pin <tag|series|latest>`: one-off unfrozen fetch per component (e.g. `--pin qemu-v11.1.4`, `--pin qemu-v11.1`, `--pin latest`). Cannot combine with `--locked`.
- `--locked`: fail closed on the effective lock: zero API calls, missing target/checksum = error.
- `lock --update [--pin …]`: (re)pin from live releases into the tier-2 (or explicit) lockfile; the only step allowed to compute trust-on-first-use hashes.

## Global flags

- `--json`: machine-readable JSON on stdout (progress stays on stderr)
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

`lab-qemu-resolver` is distributed under the terms of the [MIT License](https://github.com/jzombie/lab-qemu-portable/blob/main/LICENSE-MIT).

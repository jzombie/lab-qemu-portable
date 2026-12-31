# lab-qemu-portable

Portable, zero-install builds of **[QEMU](https://www.qemu.org)** and **[wimlib](https://wimlib.net)** for Windows, Linux, and macOS, plus a mirrored **[virtio-win](https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/)** driver pack for Windows guests.

> **Windows zip:** no installer/admin, SDL-only, WHPX + TCG, DLLs + firmware included.
> **Linux tar.xz:** glibc 2.35 floor, KVM + TCG, `.so` bundled, no `apt` needed.
> **macOS tar.gz (Apple Silicon):** HVF + TCG, adhoc-signed.
>
> Upstream Windows is a GTK installer; Linux needs deps; this is extract-and-run for headless use.

> **Status:** the Windows zip is CI smoke-tested (`smoke-qemu.sh`: version/accel/firmware/boot),
> but the maintainer hasn't manually run it on physical Windows.
> Primary validated use is headless Windows guests via `windows-headless`,
> typically driving Windows from macOS/Linux over SSH. Native Windows run reports welcome.

- **QEMU** (`qemu-vX.Y.Z` releases): system emulator matching the host CPU + `qemu-img` disk tool + firmware (SeaBIOS, EDK2, vgabios). Hardware acceleration per OS: KVM (Linux), HVF (macOS), WHPX (Windows), TCG fallback everywhere.
- **wimlib** (`wimlib-vX.Y.Z` releases): `wimlib-imagex` WIM capture/apply tool + its libs. Overlays onto a QEMU tree (drop `bin/wimlib-imagex` next to the QEMU binaries).
- **virtio-win driver pack** (`drivers-YYYYMMDD` releases): verified mirror of the Fedora `virtio-win.iso` (rsynced from `stable-virtio`, SHA256-checked). Attach as a second cdrom for headless Windows installs alongside the installer ISO and your `Autounattend.xml` drive.

> **Portable = folders, not single-file exes.** Firmware data files must sit next to the binary, plus dynamically-linked accel/runtime libs. Static single-file linking is unsupported upstream for these paths.

These builds are fetched automatically by
[windows-headless](https://github.com/jzombie/windows-headless)
([crates.io](https://crates.io/crates/windows-headless)), headless Windows 11
VMs from a Microsoft ISO, which downloads and SHA-256-verifies them on first
run. Everything here is equally usable standalone.

## Downloads

| Host | Archive | Inside |
|---|---|---|
| Windows x86_64 (UCRT64) | `qemu-portable-win-x64-UCRT64-<ver>.zip` | `qemu-system-x86_64.exe` + DLLs at top level, `share/` firmware |
| Windows ARM64 (CLANGARM64) | `qemu-portable-win-arm64-CLANGARM64-<ver>.zip` | `qemu-system-aarch64.exe` + DLLs at top level, `share/` firmware |
| Linux x86_64 | `qemu-portable-linux-x86_64-<ver>.tar.xz` | `bin/qemu-system-x86_64`, `bin/qemu-img`, `lib/*.so*`, `share/qemu/` |
| Linux ARM64 | `qemu-portable-linux-aarch64-<ver>.tar.xz` | `bin/qemu-system-aarch64`, `bin/qemu-img`, `lib/*.so*`, `share/qemu/` |
| macOS ARM64 (Apple Silicon) | `qemu-portable-macos-arm64-<ver>.tar.gz` | `bin/qemu-system-aarch64`, `bin/qemu-img`, `lib/*.dylib`, `share/qemu/` |

QEMU coverage: Linux ships both arches, Windows ships x64 + ARM64, macOS is Apple Silicon-only.

wimlib archives follow the same pattern (`wimlib-portable-<os>-<arch>[-<env>]-<ver>`, the `-<env>` segment on Windows) with `bin/wimlib-imagex`. wimlib covers every host in the table above except Windows ARM64 (Windows x64, Linux x86_64 and aarch64, macOS Apple Silicon); its binary only needs to match the host it runs on.

## Quick start

Download your host's archive from the
[releases page](https://github.com/jzombie/lab-qemu-portable/releases)
(see [Downloads](#downloads) above), then:

### Windows (PowerShell, no admin, no installer)

```powershell
Expand-Archive qemu-portable-win-x64-UCRT64-*.zip qemu-portable
cd qemu-portable
.\qemu-system-x86_64.exe --version

# Make a disk and boot it headless with acceleration (EDK2 UEFI for Windows 11):
.\qemu-img.exe create -f qcow2 win.qcow2 64G
.\qemu-system-x86_64.exe -accel whpx -cpu host -m 4G -smp 4 -M q35 `
  -drive if=pflash,format=raw,readonly=on,file=share/edk2-x86_64-code.fd `
  -drive file=win.qcow2,if=virtio -device virtio-net-pci,netdev=n0 -netdev user,id=n0 `
  -display none -nographic
```

For `-accel whpx` (one-time setup, needs admin):
`DISM /online /Enable-Feature /FeatureName:HypervisorPlatform`.
Without it, drop `-accel whpx` to fall back to TCG software emulation.

> On Windows ARM64, use `qemu-portable-win-arm64-CLANGARM64-*.zip` and
> `qemu-system-aarch64.exe` instead (same layout, ARM64 DLLs) with
> `-M virt` and `-drive if=pflash,format=raw,readonly=on,file=share/edk2-aarch64-code.fd`.
> WHPX on ARM64 requires Windows 11 24H2 + Apr/May 2025 updates; on older builds drop `-accel whpx` (TCG fallback).

### Linux / macOS

```bash
tar -xf qemu-portable-linux-*.tar.xz    # Linux
tar -xzf qemu-portable-macos-*.tar.gz  # macOS
./qemu-portable/bin/qemu-system-<arch> --version  # x86_64 on Intel, aarch64 on ARM (macOS: aarch64 only)

# Linux x86_64 headless guest (EDK2 + virtio):
./qemu-portable/bin/qemu-system-x86_64 -accel kvm -cpu host -m 4G -smp 4 -M q35 \
  -drive if=pflash,format=raw,readonly=on,file=qemu-portable/share/qemu/edk2-x86_64-code.fd \
  -drive file=win.qcow2,if=virtio -device virtio-net-pci,netdev=n0 -netdev user,id=n0 \
  -display none -nographic

# Linux ARM64 headless guest (EDK2 + virtio, virt board for PCIe/pflash):
./qemu-portable/bin/qemu-system-aarch64 -accel kvm -cpu host -m 4G -smp 4 -M virt \
  -drive if=pflash,format=raw,readonly=on,file=qemu-portable/share/qemu/edk2-aarch64-code.fd \
  -drive file=win.qcow2,if=virtio -device virtio-net-pci,netdev=n0 -netdev user,id=n0 \
  -display none -nographic

# macOS ARM64 headless guest (same board, HVF instead of KVM):
./qemu-portable/bin/qemu-system-aarch64 -accel hvf -cpu host -m 4G -smp 4 -M virt \
  -drive if=pflash,format=raw,readonly=on,file=qemu-portable/share/qemu/edk2-aarch64-code.fd \
  -drive file=win.qcow2,if=virtio -device virtio-net-pci,netdev=n0 -netdev user,id=n0 \
  -display none -nographic
```

Per-OS notes:

- **Linux:** Ubuntu 22.04 container build (glibc 2.35 floor); runs on Ubuntu 22.04+ / Debian 12+. Self-contained: `lib/` bundled via `$ORIGIN` RPATH, no `apt install` needed (host glibc >= 2.35 only).
- **macOS:** use `-accel hvf` with `qemu-system-aarch64`. Adhoc-signed: browser-downloaded tarballs carry a quarantine flag, clear it with `xattr -cr qemu-portable` (a `curl`/`wget` download has none).
- **Windows:** exes + DLLs at folder top level (see [Quick start](#quick-start) above).

## Resolver crates (Rust): locked fetching for consumers

The Rust workspace in `crates/` packages this repo's release resolution so
consumers (windows-headless, Go/TypeScript/shell pipelines) stop
re-implementing it. Two layers, one-way dependencies:

- **`github-release-resolver`**: generic library-only core (no QEMU
  knowledge, no binary): given `owner/repo` + ref (exact tag · `latest` ·
  latest-by-tag-prefix) + asset selector, it resolves a typed artifact and
  fetches it through reqwest + reqwest-drive (cached/throttled API +
  sidecar reads, streaming `CacheBypass` asset downloads hashed on the
  fly), verifies SHA-256 (trust order: lock entry → API digest →
  sidecar/`SHA256SUMS` → computed only during an explicit lock/update),
  caches atomically under an advisory lock, and extracts safely
  (traversal/symlink/bomb rejecting, setuid-stripping, size-capped).
- **`lab-qemu-resolver`**: the lab-qemu profile (library + CLI): the three
  streams (`qemu-v*`, `wimlib-v*`, `drivers-*`), host-target → asset mapping
  (incl. `UCRT64`/`CLANGARM64`), the established cache layout
  (`qemu-portable/<tag>/<target>/`, `wimlib-portable/<tag>/<target>/`,
  versioned `virtio-win/<tag>/`, generic `gh/<owner>/<repo>/<tag>/<asset>/`),
  and `lab-qemu.lock.json` as the trust root.

### Cache behavior

Cache behavior is strict:

- A cached archive counts as a hit only if all three are present: the
  SHA-256-verified kept archive (`.artifact/<asset>`), its provenance
  marker, and the extracted binaries.
- If any of those is missing or wrong, the cache entry is wiped and
  fetched again.
- Asset names and lockfile tags must be single path components. Tags
  with slashes are percent-encoded into one directory name. A crafted
  lockfile therefore cannot point outside the cache root.
- Verification fails closed: a mismatch is an error, never a pass.

Cache root, in order of precedence: `--cache-dir`, then
`$LAB_QEMU_CACHE_DIR`, then a workspace `.cache`, then the OS user
cache for `com.jzombie.lab-qemu-portable`. This uses cache-manager,
the same mechanism as the windows-headless downloader, and the CLI
prints the chosen root as `cache: <path> (<source>)`.

The tested pins are a single `EMBEDDED_LAB_QEMU_LOCKFILE` constant in
the `lab-qemu-resolver` CLI module (`src/cli.rs`):
`qemu-v11.1.4-77`, `wimlib-v1.14.5-62`, and
`drivers-20261221`, with a file, URL, size, and SHA-256
for each target. Run `lock --update` (canary the result first) to
write your own pins to `<cache>/lab-qemu.lock.json`, or to an explicit
`--lockfile`.

Pins: `latest` = newest of the stream, a bare series (`qemu-v11.1.4`) =
newest matching rebuild, a rebuild/date tag (`qemu-v11.1.4-77`,
`drivers-20261221`) = exact; `exact:`/`series:` prefixes override.
Global options: `--json`, `--locked`, `--cache-dir`, `--target`,
`--lockfile`, `--token` (`$GITHUB_TOKEN`/`$GH_TOKEN`), `-q`.
Exit codes distinguish failures for pipelines: `2` usage, `3` resolution,
`4` download, `5` verification, `6` extraction, `7` io/cache.
Windows publishes exist in the profile/lock, but Windows-*host*
provisioning remains untested in windows-headless.

## CI building (maintainers)

Actions → **build-qemu-portable** (or **build-wimlib-portable**) → Run workflow:

- `qemu_version` / `wimlib_version`: `auto` (latest stable) or pin `X.Y.Z`.
- `targets` (QEMU only): `native` (host-arch emulator, default) | `both` (+ foreign-arch via TCG) | `all` (every softmmu target).
- `platforms`: `all` or subset (`win-x64,win-arm64,linux-x64,linux-arm64,macos-arm64`).
- `force`: republish an existing version (e.g. toolchain rebuild).

A release publishes on full-matrix runs: new upstream versions, `force` runs, and any push to `main` touching the pipeline (a push run means pipeline files changed, so the binaries are new). PRs and no-change schedules build for validation (artifacts only). Every artifact ships a `BUILD-INFO-*.txt` provenance record and `SHA256SUMS.txt`. Releases are never overwritten: new versions take `qemu-vX.Y.Z`, rebuilds take `qemu-vX.Y.Z-<run_number>` with the squash-merged commit message as notes.

## Repo layout

```
.github/workflows/build-qemu.yml    # QEMU: resolve -> 5-platform matrix -> release
.github/workflows/build-wimlib.yml  # wimlib: same shape, own tags/artifacts (never triggers QEMU)
.github/workflows/mirror-drivers.yml # weekly verified virtio-win ISO mirror (drivers-* tags)
config/qemu/hvf-entitlements.plist  # macOS hypervisor entitlement for re-signing
scripts/resolve-qemu.sh / resolve-wimlib.sh  # pick latest (or pinned) upstream version + download tarball
scripts/build-qemu-{common,linux,macos,windows}.sh  # QEMU per-OS builds (split: apt vs brew vs MSYS2)
scripts/build-wimlib.sh             # wimlib single-file build (all legs in one script)
scripts/package-qemu-{linux,macos,windows}.sh / package-wimlib.sh  # portable trees: so/dylib/DLL bundling, path rewrite, re-sign
scripts/smoke-qemu.sh / smoke-wimlib.sh  # version/accel/firmware/boot checks per build
scripts/scrub-qemu-firmware.py      # make firmware descriptors location-independent
scripts/mirror-virtio.sh            # rsync virtio-win ISO + ISO-magic/sha256 verify
Cargo.toml / Cargo.lock             # virtual Rust workspace (resolver crates)
crates/github-release-resolver/     # generic GitHub-release resolver library
crates/lab-qemu-resolver/           # lab-qemu profile library + CLI (src/cli.rs; src/main.rs thin wrapper); EMBEDDED_LAB_QEMU_LOCKFILE const = tested pins
.github/workflows/rust-ci.yml       # path-filtered Rust fmt/clippy/test (3 OSes)
```

## Resolver CLI

`lab-qemu-resolver` fetches the builds above
with SHA-256 verification. No lockfile setup needed: tested pins are
embedded, and all state lives in the cache root:

```bash
cargo install lab-qemu-resolver --version 0.1.0-alpha
```

Commands (generated from the binary by the pre-render hook, which
captures `cargo run -p lab-qemu-resolver -- --help`, never hand-edited):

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
          Lockfile path (default: `<cache>/lab-qemu.lock.json`, embedded tested pins until `lock --update` writes one; $LAB_QEMU_LOCKFILE also respected)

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
          Lockfile path (default: `<cache>/lab-qemu.lock.json`, embedded tested pins until `lock --update` writes one; $LAB_QEMU_LOCKFILE also respected)

      --token <PAT>
          GitHub token (default: $GITHUB_TOKEN, then $GH_TOKEN)

  -q, --quiet
          Suppress progress output

  -h, --help
          Print help (see a summary with '-h')
```

It also fetches arbitrary GitHub releases (`gh fetch owner/repo@ref asset`).
See [`crates/lab-qemu-resolver/README.md`](crates/lab-qemu-resolver/README.md)
for full usage and
[`crates/github-release-resolver/README.md`](crates/github-release-resolver/README.md)
for the underlying library.

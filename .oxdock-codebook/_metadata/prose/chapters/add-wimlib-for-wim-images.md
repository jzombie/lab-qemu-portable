The wimlib overlay adds a portable `wimlib-imagex` binary and its libraries beside the QEMU binaries so WIM capture and apply run from the same extracted folder. `README.md:17`

## What the overlay adds

wimlib ships as its own release line, separate from QEMU. `README.md:119`

- `wimlib-imagex` plus its libs. `README.md:17`
- Archives follow `wimlib-portable-<os>-<arch>[-<env>]-<ver>` with `bin/wimlib-imagex`. `README.md:40`
- Covers every host in the download table except Windows ARM64. `README.md:40`
- The binary only needs to match the host it runs on. `README.md:40`

## Overlay steps

On Linux the packaged tree keeps `bin/wimlib-imagex` and `lib/*.so*`. `scripts/package-wimlib.sh:280-284`

On macOS the note says to copy `bin/wimlib-imagex` next to the QEMU binaries. `scripts/package-wimlib.sh:199-200`

On Windows the note says to copy `wimlib-imagex.exe` next to the QEMU exes. `scripts/package-wimlib.sh:96-99`

Copy the binary and any new libs into the QEMU tree, then check the version.

```bash
cp wimlib-portable/bin/wimlib-imagex qemu-portable/bin/
cp -n wimlib-portable/lib/* qemu-portable/lib/ 2>/dev/null || true
qemu-portable/bin/wimlib-imagex --version
```

This mirrors the overlay note. `scripts/package-wimlib.sh:283`

## Smoke checks

The smoke script resolves the binary under `bin/` or the tree root. `scripts/smoke-wimlib.sh:6-7`

It runs `--version` and matches `WIMLIB_VERSION` when set. `scripts/smoke-wimlib.sh:35-40`

It probes `capture --help` and `apply --help`. `scripts/smoke-wimlib.sh:42-46`

It calls `info` on a missing file to ensure no hang. `scripts/smoke-wimlib.sh:48-51`

On macOS it verifies the codesign signature. `scripts/smoke-wimlib.sh:53-56`

## Build and release flow

The wimlib pipeline mirrors QEMU: resolve, build, package, smoke, release. `README.md:119` See [build and release across platforms](chapter:build-and-release-in-ci) for workflow inputs.

```mermaid
flowchart LR
  Resolve[Resolve version] --> Build[Build wimlib]
  Build --> Package[Package portable tree]
  Package --> Smoke[Smoke test]
  Smoke --> Release[Release artifact]
```

Version resolution picks latest or pinned upstream and downloads the tarball. `scripts/resolve-wimlib.sh:26` `scripts/resolve-wimlib.sh:34-42`

The build script compiles all OS legs in one file. `scripts/build-wimlib.sh:2-4`

Packaging bundles third party libs and rewrites rpaths on Linux. `scripts/package-wimlib.sh:217-220` `scripts/build-wimlib.sh:105-109`

Releases publish from the build workflow. `README.md:106` `README.md:119`

Run `bash scripts/smoke-wimlib.sh` against the overlaid tree to confirm `wimlib-imagex` works (`scripts/smoke-wimlib.sh:4`, `scripts/smoke-wimlib.sh:35-36`).

Picking the right archive means matching your host operating system and CPU to one of the published builds.

Published host and archive pairs (`README.md:30-36`):

| Host | Archive | Inside |
|---|---|---|
| Windows x86_64 (UCRT64) | `qemu-portable-win-x64-UCRT64-<ver>.zip` | `qemu-system-x86_64.exe` plus DLLs at top level, `share/` firmware |
| Windows ARM64 (CLANGARM64) | `qemu-portable-win-arm64-CLANGARM64-<ver>.zip` | `qemu-system-aarch64.exe` plus DLLs at top level, `share/` firmware |
| Linux x86_64 | `qemu-portable-linux-x86_64-<ver>.tar.xz` | `bin/qemu-system-x86_64`, `bin/qemu-img`, `lib/*.so*`, `share/qemu/` |
| Linux ARM64 | `qemu-portable-linux-aarch64-<ver>.tar.xz` | `bin/qemu-system-aarch64`, `bin/qemu-img`, `lib/*.so*`, `share/qemu/` |
| macOS ARM64 (Apple Silicon) | `qemu-portable-macos-arm64-<ver>.tar.gz` | `bin/qemu-system-aarch64`, `bin/qemu-img`, `lib/*.dylib`, `share/qemu/` |

## Platform coverage
- Linux ships both architectures, Windows ships x64 and ARM64, and macOS is Apple Silicon only (`README.md:38`).
- Windows x64 uses the UCRT64 environment and ARM64 uses CLANGARM64, built on `windows-11-arm` (`scripts/select-platforms.py:41-51`). WHPX on ARM64 needs Windows 11 24H2 plus the April or May 2025 updates; on older builds drop the acceleration flag and use TCG (`README.md:67-70`).
- The Windows zip is CI smoke tested but not manually run on physical Windows (`README.md:11-12`). For a validated headless path, prefer a Linux or macOS archive (`README.md:13-14`). See [validation limits](chapter:know-validation-limits).
- Linux builds run in an Ubuntu 22.04 container pinned by digest, which sets a glibc 2.35 floor (`scripts/select-platforms.py:21-37`). The resulting binary runs on hosts with glibc 2.35 or newer, such as Ubuntu 22.04 and Debian 12 (`README.md:100`).

macOS builds target Apple Silicon only and are adhoc signed (`scripts/select-platforms.py:16-19`). Tarballs downloaded in a browser carry a quarantine flag that must be cleared before running (`README.md:101`).

wimlib archives follow the same `wimlib-portable-<os>-<arch>[-<env>]-<ver>` pattern and cover every host except Windows ARM64 (`README.md:40`, `scripts/select-platforms.py:64-75`).

The `platforms` input accepts a comma separated subset of `win-x64,win-arm64,linux-x64,linux-arm64,macos-arm64`. The selector validates the keys and prints the selected matrix (`README.md:110`, `scripts/select-platforms.py:85-94`).

```mermaid
flowchart LR
  A[Platforms input] --> B[Validate keys]
  B --> C[Selected matrix]
  C --> D[Publish decision]
  C --> E[glibc floor]
```

```bash
WANT=linux-x64,macos-arm64 PIPELINE=qemu python3 scripts/select-platforms.py
```

Download your host's archive from the releases page (`README.md:44`), then follow [Extract and boot a guest](chapter:extract-and-boot) for extraction and boot. Before booting, verify the binary with the `--version` check documented at `README.md:77` by running `./qemu-portable/bin/qemu-system-x86_64 --version`.

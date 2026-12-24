The smoke test in `scripts/smoke-qemu.sh` verifies a packaged portable QEMU tree by running the native emulator, its disk tool, firmware files, a headless boot, and a real VNC authentication handshake against the build (`scripts/smoke-qemu.sh:1-6`).

```mermaid
flowchart TD
  A[Resolve native emulator] --> B[Version check]
  B --> C[Acceleration backends]
  C --> D[Disk image check]
  D --> E[Firmware files present]
  E --> F[Headless TCG boot]
  F --> G[VNC DES proof]
  G --> H[macOS codesign verify]
```

The test is shared across all three platforms and runs against the packaged tree left in place after packaging (`scripts/package-qemu-linux.sh:127`, `scripts/package-qemu-macos.sh:133`).

The Windows package leaves its tree in place too (`scripts/package-qemu-windows.sh:125`). The test resolves the native emulator first via `scripts/get-host-arch.sh`, which accounts for Windows MSYS2 running under emulation (`scripts/get-host-arch.sh:7-10`).

On macOS the test clears quarantine bits and runs a bounded `spctl` assessment before any QEMU invocation (`scripts/smoke-qemu.sh:70-78`). Every guest binary invocation uses the portable `with_timeout` wrapper because a signed binary can stall in Gatekeeper (`scripts/smoke-qemu.sh:7-9`, `scripts/smoke-qemu.sh:38-53`).

The first functional check runs the native emulator with `--version` and, when `QEMU_VERSION` is set, greps the expected version string (`scripts/smoke-qemu.sh:80-85`). `QEMU_VERSION` is optional; when it is unset the version assertion is skipped (`scripts/smoke-qemu.sh:10`, `scripts/smoke-qemu.sh:83-85`).

Then it runs `-accel help` and requires at least one of tcg, kvm, hvf, or whpx (`scripts/smoke-qemu.sh:87-90`).

For aarch64 builds it also runs `-M help` and requires the `virt` machine (`scripts/smoke-qemu.sh:91-95`).

The disk tool check creates a 64 MB qcow2 image with `qemu-img create` and reads it back with `qemu-img info`, expecting `qcow2` in the output (`scripts/smoke-qemu.sh:97-105`).

Firmware presence is checked by locating either `share/qemu` or `share` under the tree (`scripts/smoke-qemu.sh:107-111`).

The headless boot probe runs the native emulator under TCG with a SeaBIOS or EDK2 firmware file and expects the process to time out, meaning the guest ran (`scripts/smoke-qemu.sh:113-132`).

A timeout exit code of 124 or 137 counts as success (`scripts/smoke-qemu.sh:132`).

The VNC DES proof spawns QEMU with a VNC server protected by a password, sets the password over QMP, and performs a real RFB handshake as a client (`scripts/qemu-vnc-des-probe.py:245-304`). It reads the 16 byte challenge, encrypts it with DES using the password derived key, and requires the server to reply auth OK (`scripts/qemu-vnc-des-probe.py:298-304`). The probe's DES implementation self tests against the FIPS known answer vector first (`scripts/qemu-vnc-des-probe.py:170-180`).

On macOS the test ends with `codesign --verify --verbose` on the native emulator (`scripts/smoke-qemu.sh:152-155`).

A successful run prints `SMOKE-OK` (`scripts/smoke-qemu.sh:157`).

Any failed check prints `SMOKE-FAIL` and exits 1 (`scripts/smoke-qemu.sh:17`).

The smoke test is the CI gate behind the status note in the README: Windows zips are CI smoke tested but not manually run on physical Windows (`README.md:11-12`). For the validation limits see [validation limits](chapter:know-validation-limits). For the CI pipeline that invokes these checks see [build and release across platforms](chapter:build-and-release-in-ci).

To validate the DES implementation alone:

```bash
python3 scripts/qemu-vnc-des-probe.py --self-test
```

To run the full smoke test against an extracted tree:

```bash
PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh
```

Run `PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh` against an extracted tree to reproduce the CI gate (`scripts/smoke-qemu.sh:10-12`).

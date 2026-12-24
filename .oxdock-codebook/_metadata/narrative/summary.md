# lab-qemu-portable

Portable builds of QEMU and wimlib for Windows, Linux, and macOS, plus a mirrored virtio-win driver pack for Windows guests. `README.md:3` `README.md:16`

## Audience and problem

The intended users are developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready to run QEMU build. `README.md:14` `scripts/package-qemu-linux.sh:117`

Upstream QEMU is distributed as installers or system packages that assume installed dependencies and non relocatable firmware paths. `README.md:9` `scripts/package-qemu-linux.sh:37`

A user cannot simply extract an archive and run an accelerated guest because QEMU needs installer setup, host libraries, and adjacent firmware files. `scripts/package-qemu-linux.sh:39` `scripts/scrub-qemu-firmware.py:6`

## Guide and value

Builds are produced by a multi platform CI pipeline, smoke tested for version, acceleration, firmware, and headless boot, and shipped with SHA256SUMS. `README.md:106` `scripts/smoke-qemu.sh:4`

Portable means folders, not single file executables: firmware data files must sit next to the binary, plus dynamically linked accel and runtime libraries. `README.md:20` `scripts/package-qemu-linux.sh:37`

## Plan

Download your host's archive, extract it, then run the bundled qemu system binary with an acceleration flag and firmware path. `README.md:44` `README.md:51`

- Windows x86_64 uses `qemu-portable-win-x64-UCRT64-<ver>.zip` with `qemu-system-x86_64.exe` and DLLs at the top level. `README.md:32`
- Linux x86_64 uses `qemu-portable-linux-x86_64-<ver>.tar.xz` with `bin/qemu-system-x86_64`, `bin/qemu-img`, `lib/*.so*`, and `share/qemu/`. `README.md:34`
- macOS ARM64 uses `qemu-portable-macos-arm64-<ver>.tar.gz` with `bin/qemu-system-aarch64`, `bin/qemu-img`, `lib/*.dylib`, and `share/qemu/`. `README.md:36`

## Action

Extract and boot a guest using the commands in the README quick start. `README.md:42` `scripts/smoke-qemu.sh:80`

```powershell
Expand-Archive qemu-portable-win-x64-UCRT64-*.zip qemu-portable
cd qemu-portable
.\qemu-system-x86_64.exe --version
```

```bash
tar -xf qemu-portable-linux-*.tar.xz
./qemu-portable/bin/qemu-system-x86_64 --version
```

Linux builds target a glibc 2.35 floor and bundle shared libraries via an origin RPATH, so no apt install is needed. `README.md:100` `scripts/package-qemu-linux.sh:42`

macOS builds are adhoc signed for HVF and may need quarantine cleared with `xattr -cr qemu-portable`. `README.md:101` `scripts/package-qemu-macos.sh:104`

Firmware descriptors are scrubbed to basenames so the tree stays relocatable regardless of extract location. `scripts/scrub-qemu-firmware.py:5` `scripts/scrub-qemu-firmware.py:31`

## Outcome

A headless guest boots with KVM, HVF, WHPX, or TCG using the bundled firmware and libraries from the extracted folder. `scripts/smoke-qemu.sh:113` `scripts/package-qemu-linux.sh:116`

wimlib archives overlay onto a QEMU tree by dropping `bin/wimlib-imagex` next to the QEMU binaries, and the virtio-win driver pack is a verified mirror of the Fedora ISO. `README.md:17` `scripts/mirror-virtio.sh:4`

## Validation limits

The Windows zip is CI smoke tested but the maintainer has not manually run it on physical Windows. `README.md:11` `README.md:12`

Native Windows run reports are welcome, and the primary validated use is headless Windows guests driven from macOS or Linux over SSH. `README.md:13` `README.md:14`

## Chapters

- [Run a Headless Guest Without Installing QEMU](01-run-headless-guest-without-installing.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build extract and run without host setup.

- [Choose the Archive for Your Host](02-choose-your-archive.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build choose the right archive.

- [Extract and Boot a Guest](03-extract-and-boot.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build extract and verify a guest.

- [Keep Firmware Beside the Binary](04-keep-firmware-beside-binary.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build keep firmware beside the binary.

- [Bundle Runtime Libraries](05-bundle-runtime-libraries.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build bundle runtime libraries.

- [Make Firmware Descriptors Location-Independent](06-make-firmware-relocatable.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build make firmware descriptors relocatable.

- [Know the Validation Limits](07-know-validation-limits.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build learn Windows zips are CI-tested only.

- [Verify Builds With Smoke Tests](08-verify-with-smoke-tests.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build verify builds with smoke tests.

- [Build and Release Across Platforms](09-build-and-release-in-ci.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build build and release across platforms.

- [Add wimlib for WIM Capture and Apply](10-add-wimlib-for-wim-images.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build overlay wimlib for WIM workflows.

- [Mirror virtio-win Drivers for Guests](11-mirror-virtio-drivers.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build mirror virtio-win drivers.

- [From Host Setup Fights to Extract and Run](12-from-setup-fights-to-extract-and-run.md): Developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH, and need a ready-to-run QEMU build move to extract-and-run workflow.

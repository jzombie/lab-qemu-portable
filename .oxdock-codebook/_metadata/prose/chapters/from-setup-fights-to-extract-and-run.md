Extracting a host archive and booting the bundled emulator end to end ties the earlier chapters together. `README.md:44-46` `README.md:79-83`

## What the portable tree contains

The links below tie those pieces into the full path from build to running guest.

- Upstream setup gap and portable meaning: [running without installing](chapter:run-headless-guest-without-installing). `README.md:9`
- Host archive choice: [choosing an archive](chapter:choose-your-archive). `README.md:28-38`
- Runtime library bundling: [shipping libs beside the binary](chapter:bundle-runtime-libraries). `scripts/package-qemu-linux.sh:37-44`
- Firmware beside the binary: [firmware placement](chapter:keep-firmware-beside-binary). `README.md:20`
- Firmware relocatability: [scrubbing descriptors](chapter:make-firmware-relocatable). `scripts/scrub-qemu-firmware.py:4-5`
- Validation limits: [what CI does not check](chapter:know-validation-limits). `README.md:11-12`
- Extraction and boot: [booting from an archive](chapter:extract-and-boot). `README.md:44-46`
- Smoke tests: [the smoke gate](chapter:verify-with-smoke-tests). `scripts/smoke-qemu.sh:4-6`
- CI build and release: [pipeline and publishing](chapter:build-and-release-in-ci). `README.md:106-113`
- wimlib overlay: [WIM capture and apply](chapter:add-wimlib-for-wim-images). `README.md:17`
- virtio driver mirror: [mirroring drivers](chapter:mirror-virtio-drivers). `scripts/mirror-virtio.sh:2-4`

## Extract and boot

Extraction and verification steps are in [booting from an archive](chapter:extract-and-boot). `README.md:44-46` `README.md:74-77`

```bash
tar -xf qemu-portable-linux-*.tar.xz
./qemu-portable/bin/qemu-system-x86_64 --version
```

For Windows and macOS extraction, see [booting from an archive](chapter:extract-and-boot). `README.md:48-53`

Validate any extracted tree with [the smoke gate](chapter:verify-with-smoke-tests). `scripts/smoke-qemu.sh:10-12`

Command sets live in [booting from an archive](chapter:extract-and-boot) and [the smoke gate](chapter:verify-with-smoke-tests). `README.md:44-46`

KVM boot uses the bundled EDK2 firmware path. `README.md:79-83`

Boot commands for Linux are in [booting from an archive](chapter:extract-and-boot). `README.md:79-83`

On Windows, use WHPX and the firmware under `share/`. `README.md:55-60`

Windows boot commands are in [booting from an archive](chapter:extract-and-boot). `README.md:55-60`

On macOS, clear quarantine and use HVF. `README.md:91-95` `README.md:101`

macOS boot commands are in [booting from an archive](chapter:extract-and-boot). `README.md:91-95`

## Verify before trusting a tree

The smoke test checks version, acceleration, `qemu-img`, firmware, a TCG boot probe, and a VNC DES proof. `scripts/smoke-qemu.sh:4-6` `scripts/smoke-qemu.sh:113-150`

Run it against an extracted or built tree. `scripts/smoke-qemu.sh:10-12`

Smoke test commands are in [the smoke gate](chapter:verify-with-smoke-tests). `scripts/smoke-qemu.sh:10-12`

## From build to running guest

```mermaid
flowchart LR
  A[Build tree] --> B[Scrub firmware descriptors]
  B --> C[Bundle runtime libraries]
  C --> D[Smoke test tree]
  D --> E[Publish archive]
  E --> F[Download and extract]
  F --> G[Run emulator]
```

The package script scrubs firmware before bundling libraries. `scripts/package-qemu-linux.sh:28`

It then verifies dependency closure and the glibc floor. `scripts/package-qemu-linux.sh:94-105` `scripts/package-qemu-linux.sh:121-122`

Extract your host archive, run `./qemu-portable/bin/qemu-system-x86_64 --version` (`README.md:74-77`), then run `PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh` (`scripts/smoke-qemu.sh:10-12`) before booting a guest.
The smoke test proves version, acceleration, firmware, and headless boot on the native emulator, but it does not prove a run on physical Windows (`README.md:11-12`).

## What CI checks

The shared smoke test validates the native arch emulator only (`scripts/smoke-qemu.sh:2-3`). It checks `--version`, accel backends, `qemu-img`, firmware presence, a headless TCG boot probe, and a VNC DES proof (`scripts/smoke-qemu.sh:4`).

No KVM, HVF, or WHPX is required, so the same checks run on any host (`scripts/smoke-qemu.sh:6`).

The accel check lists backends, but the boot probe runs only under TCG (`scripts/smoke-qemu.sh:87-90`, `scripts/smoke-qemu.sh:113-132`).

## What stays unvalidated

The Windows zip is CI smoke tested for version, acceleration, firmware, and boot, but the maintainer has not manually run it on physical Windows (`README.md:11-12`).

Primary validated use is headless Windows guests driven from macOS or Linux over SSH (`README.md:13-14`). Native Windows run reports are welcome (`README.md:14`).

## Reproduce the checks locally

```bash
PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh
# fallback: confirm the binary reports its version
./qemu-portable/bin/qemu-system-x86_64 --version
```

Set `QEMU_VERSION` to pin the expected version string (`scripts/smoke-qemu.sh:10`).

## Next action

Run `PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh` against your extracted tree to reproduce the CI checks locally (`scripts/smoke-qemu.sh:10-12`). If you run the Windows zip on physical Windows, report results to the maintainer (`README.md:14`).

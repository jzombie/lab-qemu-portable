Scrubbing firmware descriptors rewrites each absolute path to a basename, keeping firmware beside the QEMU binary so the archive runs from any extract location (`scripts/scrub-qemu-firmware.py:2-5`, `scripts/scrub-qemu-firmware.py:31`).

Each host packager copies the whole share tree and scrubs firmware descriptors, in the order shown (`scripts/package-qemu-linux.sh:34`, `scripts/package-qemu-macos.sh:18`):

- Linux scrubs `ROOT/share/qemu`, then copies the staged root into `qemu-portable` (`scripts/package-qemu-linux.sh:28`, `scripts/package-qemu-linux.sh:34`).
- macOS copies `share` into `qemu-portable/share`, then scrubs (`scripts/package-qemu-macos.sh:18`, `scripts/package-qemu-macos.sh:22`).
- Windows copies `share` to `qemu-portable/share`, then scrubs (`scripts/package-qemu-windows.sh:33`, `scripts/package-qemu-windows.sh:37`).

The resulting archives place firmware under `share/qemu` on Unix and `share` on Windows (`README.md:32-36`).

## Descriptors become basenames

- Firmware JSON descriptors ship with absolute paths from the build runner; the scrub rewrites each `"filename"` value to its basename (`scripts/scrub-qemu-firmware.py:2-5`, `scripts/scrub-qemu-firmware.py:31`).
- It targets `firmware/*.json` under the share directory (`scripts/scrub-qemu-firmware.py:17-18`, `scripts/scrub-qemu-firmware.py:29`).
- The pattern covers `bios-256k.bin`, `edk2-*.fd`, `vgabios*`, `kvmvapic.bin`, and `etc/*` (`scripts/scrub-qemu-firmware.py:22-25`).
- The script is pure Python to avoid GNU and BSD sed differences (`scripts/scrub-qemu-firmware.py:6-7`).

## Smoke test checks presence

After packaging, the smoke test resolves the firmware directory and fails on a missing bios or pflash image before booting (`scripts/smoke-qemu.sh:107-111`, `scripts/smoke-qemu.sh:117-128`).

```mermaid
flowchart LR
  A[Stage build] --> B[Copy firmware tree]
  B --> C[Scrub descriptors]
  C --> D[Smoke check]
```

## Run the scrub and smoke test

```bash
python3 scripts/scrub-qemu-firmware.py qemu-portable/share/qemu
PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh
```

Run `PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh` to confirm firmware files resolve and the native emulator boots under TCG (`scripts/smoke-qemu.sh:157`).

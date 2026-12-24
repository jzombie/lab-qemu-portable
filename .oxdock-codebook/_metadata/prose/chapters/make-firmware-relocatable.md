Each platform packager runs the firmware scrub before archiving, so shipped descriptors never carry build machine paths. The rewrite itself is covered in [Keep Firmware Beside the Binary](chapter:keep-firmware-beside-binary).

## Packaging calls

Each platform package script invokes the scrub on the staged firmware tree before bundling:

- Linux: `python3 "${SCRIPT_DIR}/scrub-qemu-firmware.py" "${ROOT}/share/qemu"` (`scripts/package-qemu-linux.sh:28`)
- macOS: `python3 "${SCRIPT_DIR}/scrub-qemu-firmware.py" "$OUT/share/qemu"` (`scripts/package-qemu-macos.sh:22`)
- Windows: `python3 "${SCRIPT_DIR}/scrub-qemu-firmware.py" "$OUT/share"` (`scripts/package-qemu-windows.sh:37`)

The Windows call passes the `share` root rather than `share/qemu` because the script appends `firmware` itself (`scripts/scrub-qemu-firmware.py:17`). On all three platforms the rewrite happens before the archive is created (`scripts/package-qemu-linux.sh:28`).

## Missing firmware is not an error

If the firmware directory is absent the script prints a skip message and exits zero, so packaging does not fail for trees without firmware (`scripts/scrub-qemu-firmware.py:17-20`).

## Usage and output

The script takes the share directory as its only argument and exits with usage if none is given (`scripts/scrub-qemu-firmware.py:13-15`). It scans every `*.json` file in the firmware directory and rewrites descriptors in place (`scripts/scrub-qemu-firmware.py:29-31`). It prints each file it changes and a final count (`scripts/scrub-qemu-firmware.py:34-36`).

```mermaid
flowchart LR
  A[Staged share tree] --> B[Scrub call]
  B --> C{firmware dir?}
  C -- no --> D[skip and exit zero]
  C -- yes --> E[scan json files]
  E --> F[rewrite in place]
  F --> G[archive]
```

## Run it locally

To scrub a tree you extracted or built locally, point the script at the `share/qemu` directory:

```sh
python3 scripts/scrub-qemu-firmware.py ./qemu-portable/share/qemu
bash scripts/package-qemu-linux.sh
```

The package script invokes the scrub at `scripts/package-qemu-linux.sh:28`. After scrubbing, inspect `firmware/*.json` to confirm every value is a bare name, then run `PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh` to confirm firmware resolves and the native emulator boots under TCG (`scripts/smoke-qemu.sh:107-111`).

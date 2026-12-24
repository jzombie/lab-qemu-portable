Verifying an extracted tree and launching the bundled emulator under KVM, HVF, or TCG confirms the portable build (`scripts/smoke-qemu.sh:4`, `README.md:79-95`).

## Extract on Windows

Download your host's archive, then extract and verify the binary (`README.md:44-46`):

```powershell
Expand-Archive qemu-portable-win-x64-UCRT64-*.zip qemu-portable
cd qemu-portable
.\qemu-system-x86_64.exe --version
```

The archive places `qemu-system-x86_64.exe` plus DLLs at the top level and firmware under `share/` (`README.md:32`).

For Windows ARM64, use `qemu-portable-win-arm64-CLANGARM64-*.zip` and `qemu-system-aarch64.exe` with the same layout (`README.md:67-68`).

## Extract on Linux and macOS

```bash
tar -xf qemu-portable-linux-*.tar.xz
./qemu-portable/bin/qemu-system-x86_64 --version
```

Binaries sit under `bin/`, libraries under `lib/`, firmware under `share/qemu/` (`README.md:34`, `README.md:36`).

Linux trees bundle their libraries and rewrite RPATH so the tree runs without apt installs (`scripts/package-qemu-linux.sh:37-44`).

Boot headless with KVM, HVF, or TCG using the firmware path in the commands above (`README.md:79-95`):

```bash
./qemu-portable/bin/qemu-system-x86_64 -accel kvm -cpu host -m 4G -smp 4 -M q35 \
  -drive if=pflash,format=raw,readonly=on,file=qemu-portable/share/qemu/edk2-x86_64-code.fd \
  -drive file=win.qcow2,if=virtio -device virtio-net-pci,netdev=n0 -netdev user,id=n0 \
  -display none -nographic
```

On macOS, clear quarantine bits before running (`README.md:101`):

```bash
xattr -cr qemu-portable
```

## Verify the tree

The smoke test checks `--version`, acceleration backends, `qemu-img`, firmware presence, and a TCG boot probe (`scripts/smoke-qemu.sh:4`).

Run it against an extracted tree:

```bash
PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh
```

Native emulator selection follows the host architecture (`scripts/smoke-qemu.sh:55-66`).

The script validates `qemu-img` create and info (`scripts/smoke-qemu.sh:97-105`).

Firmware checks use `share/qemu` on Unix and `share` on Windows (`scripts/smoke-qemu.sh:107-111`).

The boot probe expects the guest to run until timeout under TCG (`scripts/smoke-qemu.sh:113-132`).

## Boot a guest

Create a disk and launch headless (`README.md:55-60`):

```powershell
.\qemu-img.exe create -f qcow2 win.qcow2 64G
.\qemu-system-x86_64.exe -accel whpx -cpu host -m 4G -smp 4 -M q35 `
  -drive if=pflash,format=raw,readonly=on,file=share/edk2-x86_64-code.fd `
  -drive file=win.qcow2,if=virtio -device virtio-net-pci,netdev=n0 -netdev user,id=n0 `
  -display none -nographic
```

Run `PORTABLE_DIR=./qemu-portable bash scripts/smoke-qemu.sh` to validate any extracted tree (`scripts/smoke-qemu.sh:10`), then continue with [firmware placement](chapter:keep-firmware-beside-binary) and [runtime libraries](chapter:bundle-runtime-libraries).

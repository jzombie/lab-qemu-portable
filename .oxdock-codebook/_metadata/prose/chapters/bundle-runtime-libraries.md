The portable tree bundles the runtime libraries the emulator links against, so it runs from its own folder without installing system packages (`README.md:6`, `README.md:100`).

Linux keeps glibc and the loader host provided, while glib, pixman, slirp, SDL2, libusb, libseccomp, `libcap-ng`, libffi, zlib, and libstdc++ ship in `lib/` with an `$ORIGIN` RPATH (`scripts/package-qemu-linux.sh:39-41`).

macOS and Windows bundle their own equivalents into `lib/` or beside the exes (`scripts/package-qemu-macos.sh:27-33`, `scripts/package-qemu-windows.sh:55-61`).

Firmware descriptors are scrubbed to be location independent first (`scripts/package-qemu-linux.sh:28`); that step is covered in [scrubbing descriptors](chapter:make-firmware-relocatable).

## How the closure is built

- Linux copies every non host library reported by `ldd` into `lib/`, repeating until no new file appears (`scripts/package-qemu-linux.sh:61-82`), then points binaries at `lib/` and libs at each other with `patchelf` (`scripts/package-qemu-linux.sh:84-93`).
- macOS does the same for non system dylibs, including transitive chains across prefixes (`scripts/package-qemu-macos.sh:27-33`, `scripts/package-qemu-macos.sh:34-54`).
- Windows collects DLLs with `ntldd -R`, resolves them under `MINGW_PREFIX`, and repeats for transitive deps (`scripts/package-qemu-windows.sh:39-46`, `scripts/package-qemu-windows.sh:78-95`).

```mermaid
flowchart LR
  A[Scan binary deps] --> B[Copy missing libs]
  B --> C[Rewrite load paths]
  C --> D[Verify closure]
  D -->|missing| B
```

## Verify the closure

The Linux packager fails the build if any `not found` remains in `ldd` output (`scripts/package-qemu-linux.sh:94-105`); macOS does the same for unresolved `@executable_path` refs (`scripts/package-qemu-macos.sh:73-99`). Run the same check by hand after extraction.

```bash
ldd ./qemu-portable/bin/qemu-system-x86_64 | grep "not found" || echo "closure OK"
```

Smoke tests then verify version, acceleration, firmware, and boot (`scripts/smoke-qemu.sh:4-5`); see [running the smoke tests](chapter:verify-with-smoke-tests). Run `QEMU_VERSION=9.2.0 bash scripts/package-qemu-linux.sh` to produce `dist/qemu-portable-linux-x86_64-9.2.0.tar.xz` and confirm the closure check passes (`scripts/package-qemu-linux.sh:124-128`).

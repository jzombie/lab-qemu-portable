`oxdock-codebook` ships portable QEMU builds that boot a headless guest straight from an extracted folder, with no installer, system libraries, or firmware paths to chase. (`README.md:3`, `README.md:9`)

## Who needs this

The audience is developers and operators who run headless Windows guests from macOS or Linux hosts, often over SSH. (`README.md:3`, `README.md:13-14`)

## Why upstream is not enough

Upstream QEMU arrives as a GTK installer on Windows and as host packages on Linux, so a user cannot simply extract an archive and run an accelerated guest. (`README.md:9`)

A guest cannot boot until QEMU has installer setup, host libraries, and adjacent firmware files in place. (`README.md:9`, `README.md:20`)

The Windows zip is `CI smoke-tested` (version, accel, firmware, boot), but the maintainer has not manually run it on physical Windows. (`README.md:11-12`)

A portable emulator should carry its own dependencies and firmware instead of making the user assemble them. (`README.md:20`, `scripts/package-qemu-linux.sh:37-38`)

## What portable means here

Firmware data files sit next to the binary, and runtime libraries ship in `lib/` with an `$ORIGIN` RPATH on Linux. (`scripts/package-qemu-linux.sh:28-30`, `scripts/package-qemu-linux.sh:37-42`)

The Linux build bundles every shared library except the glibc and loader core, which stay host provided, and pins a glibc 2.35 floor. (`scripts/package-qemu-linux.sh:39-44`, `scripts/package-qemu-linux.sh:110-113`)

## Verify it runs

After extracting, confirm the binary reports its version. (`README.md:53`, `README.md:77`)

```bash
# Linux / macOS
./qemu-portable/bin/qemu-system-x86_64 --version

# Windows (PowerShell)
.\qemu-system-x86_64.exe --version
```

## Next step

Download your host's archive from the releases page, extract it, then run `./qemu-portable/bin/qemu-system-x86_64 --version` (or `\.qemu-system-x86_64.exe --version` on Windows) to confirm it starts. (`README.md:44-46`, `README.md:77`) To pick the right archive for your host, see [choose the archive for your host](chapter:choose-your-archive).
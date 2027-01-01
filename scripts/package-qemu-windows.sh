#!/usr/bin/env bash
# Package Windows portable tree -> dist/qemu-portable-win-<arch>-<env>-<ver>.zip
# SDL-only (no GTK assets). Recursive DLL collection via ntldd -R with
# objdump fallback. Runs under MSYS2 bash.
# Arch-aware: WIN_ARCH is x64 on UCRT64/x86_64 hosts, arm64 on
# CLANGARM64/aarch64 hosts (native emulator qemu-system-x86_64.exe vs
# qemu-system-aarch64.exe respectively).
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Must match build-qemu-windows.sh: direct install into a real workspace path
# (no DESTDIR staging on Windows — see comment there).
ROOT="$PWD/wininstall"
DIST_DIR="${DIST_DIR:-$PWD/dist}"
VER="${QEMU_VERSION:?set QEMU_VERSION}"
ENV_TAG="${MSYSTEM:-UCRT64}"
# Canonical Windows arch tag for the zip name + README (x64|arm64).
# Key off $MSYSTEM via get-host-arch.sh, not `uname -m`: on ARM64 hosts
# the MSYS2 runtime can be an x86_64 build running under emulation.
HOST_ARCH="$("${SCRIPT_DIR}/get-host-arch.sh")"
case "$HOST_ARCH" in
  arm64|aarch64) WIN_ARCH="arm64"; NATIVE_EXE="qemu-system-aarch64.exe" ;;
  *) WIN_ARCH="x64"; NATIVE_EXE="qemu-system-x86_64.exe" ;;
esac

# Windows upstream layout (bindir=., datadir=share): exes live in the install
# ROOT, firmware in ROOT/share. QEMU resolves datadir as <exe-dir>/share, so
# the portable tree keeps exes + DLLs at $OUT/ root with share/ alongside
# (same as official portable zips) — NOT bin/share.
OUT="$PWD/qemu-portable"
rm -rf "$OUT"
mkdir -p "$OUT"
cp -a "${ROOT}/"*.exe "$OUT/"
cp -a "${ROOT}/share" "$OUT/"
mkdir -p "$OUT/etc"
cp -a "${ROOT}/etc/." "$OUT/etc/" 2>/dev/null || true

python3 "${SCRIPT_DIR}/scrub-qemu-firmware.py" "$OUT/share"
# QEMU 11.2 dropped edk2-i386-vars.fd; carry the template (ensure-edk2-i386-vars.py).
python3 "${SCRIPT_DIR}/ensure-edk2-i386-vars.py" "$OUT/share"

collect_dlls() {
  local bin="$1" dest="$2"
  if command -v ntldd >/dev/null 2>&1; then
    ntldd -R "$bin" 2>/dev/null | grep -oiE '[a-z]:\\[^"]*\.dll|/[a-z0-9_./-]*\.dll' | sort -u || true
  else
    objdump -p "$bin" | grep -i 'DLL Name' | awk '{print $NF}' | sort -u
  fi
}

# Resolve DLL names to files under MINGW_PREFIX, copy next to exes.
for exe in "$OUT"/*.exe; do
  [[ -e "$exe" ]] || continue
  while read -r dll; do
    [[ -n "$dll" ]] || continue
    base="$(basename "$dll" | tr '[:upper:]' '[:lower:]')"
    # Skip real system DLLs.
    case "$base" in
      kernel32.dll|user32.dll|gdi32.dll|advapi32.dll|shell32.dll|ole32.dll|oleaut32.dll|\
      ws2_32.dll|winmm.dll|secur32.dll|crypt32.dll|bcrypt.dll|msvcrt.dll|ucrtbase.dll|\
      api-ms-*.dll|ext-ms-*.dll|ntdll.dll|comctl32.dll|comdlg32.dll|setupapi.dll|\
      dwmapi.dll|imm32.dll|version.dll|shlwapi.dll|psapi.dll|iphlpapi.dll|dnsapi.dll|\
      winhttp.dll|wintrust.dll|wevtapi.dll|powrprof.dll|dxgi.dll|d3d11.dll) continue;;
    esac
    src=""
    for cand in "${MINGW_PREFIX}/bin/${base}" "$dll"; do
      if [[ -f "$cand" ]]; then src="$cand"; break; fi
    done
    # Case-insensitive fallback search in MINGW_PREFIX/bin.
    if [[ -z "$src" && -n "${MINGW_PREFIX:-}" ]]; then
      found="$(find "${MINGW_PREFIX}/bin" -maxdepth 1 -iname "$base" -print -quit 2>/dev/null || true)"
      [[ -n "$found" ]] && src="$found"
    fi
    if [[ -n "$src" && -f "$src" && ! -f "$OUT/$(basename "$src")" ]]; then
      cp -n "$src" "$OUT/"
      echo "bundled $(basename "$src") for $(basename "$exe")"
    fi
  done < <(collect_dlls "$exe" "$OUT")
done

# Second pass: transitive deps of bundled DLLs.
for _ in 1 2 3; do
  changed=0
  for dll in "$OUT"/*.dll; do
    [[ -e "$dll" ]] || continue
    while read -r dep; do
      [[ -n "$dep" ]] || continue
      base="$(basename "$dep" | tr '[:upper:]' '[:lower:]')"
      case "$base" in kernel32.dll|user32.dll|ntdll.dll|msvcrt.dll|ucrtbase.dll|api-ms-*.dll) continue;; esac
      if [[ ! -f "$OUT/$base" ]]; then
        found=""
        [[ -n "${MINGW_PREFIX:-}" ]] && found="$(find "${MINGW_PREFIX}/bin" -maxdepth 1 -iname "$base" -print -quit 2>/dev/null || true)"
        if [[ -n "$found" ]]; then cp -n "$found" "$OUT/"; changed=1; fi
      fi
    done < <(collect_dlls "$dll" "$OUT")
  done
  [[ "$changed" == "0" ]] && break
done

echo "$VER" > "$OUT/VERSION.txt"
cat > "$OUT/README.portable.txt" <<EOF
QEMU ${VER} portable (Windows ${WIN_ARCH} ${ENV_TAG}, SDL-only, no GTK).
Run: ${NATIVE_EXE} --version
WHPX: ${NATIVE_EXE} -accel whpx -nographic
Headless: ${NATIVE_EXE} -display none -nographic
No install/admin needed. DLLs are bundled side-by-side with the exes.
EOF
# ARM64 WHPX has a hard OS floor (pre-release WHP API on older 24H2 builds
# is unsupported by QEMU); state it in the artifact so 23H2 users know
# to fall back to TCG instead of reporting a broken binary.
if [[ "$WIN_ARCH" == "arm64" ]]; then
  cat >> "$OUT/README.portable.txt" <<EOF
Note: WHPX on ARM64 requires Windows 11 24H2 + Apr/May 2025 updates; on older builds drop -accel whpx (TCG fallback).
EOF
fi

mkdir -p "$DIST_DIR"
PKG="${DIST_DIR}/qemu-portable-win-${WIN_ARCH}-${ENV_TAG}-${VER}.zip"
rm -f "$PKG"
# zip from MSYS2 preserves structure; powershell fallback if zip missing.
# NOTE: paths inside powershell's -Command string get NO MSYS conversion,
# so convert to Windows form explicitly with cygpath.
if command -v zip >/dev/null 2>&1; then
  (cd "$PWD" && zip -qr "$PKG" qemu-portable)
else
  powershell.exe -NoProfile -Command "Compress-Archive -Path '$(cygpath -w "$PWD/qemu-portable")' -DestinationPath '$(cygpath -w "$PKG")' -Force"
fi
# NOTE: keep $OUT in place — the smoke-qemu step runs next against this tree.
echo "wrote $PKG"
ls -lh "$PKG"

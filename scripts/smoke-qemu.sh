#!/usr/bin/env bash
# Shared smoke test. Native-arch emulator ONLY — no cross-arch binaries are
# built, shipped, or executed (see build-qemu-common.sh arch policy).
# Checks: --version, accel backends, qemu-img, firmware presence, headless
# TCG boot probe of the native emulator, VNC DES proof (real RFB handshake).
# No KVM/HVF/WHPX required.
# Every guest binary invocation goes through with_timeout: first launch of an
# adhoc-signed binary on macOS can stall for minutes in Gatekeeper assessment,
# and a stall must fail loudly instead of hanging the job silently.
# Env: QEMU_VERSION (expected, optional), PORTABLE_DIR (default ./qemu-portable)
set -euo pipefail
DIR="${PORTABLE_DIR:-$PWD/qemu-portable}"
# Unix layout: binaries in bin/. Windows layout: exes at the tree root
# (upstream bindir=. convention) with DLLs alongside.
if [[ -d "$DIR/bin" ]]; then BIN="$DIR/bin"; else BIN="$DIR"; fi

fail() { echo "SMOKE-FAIL: $*" >&2; exit 1; }

# Portable hard-timeout wrapper (macOS has no `timeout` command).
# Usage: with_timeout <seconds> <cmd...>. Boot probes accept rc 124 (GNU
# timeout) or 137 (SIGKILL from this wrapper) as "guest ran past timeout".
# On timeout, macOS runners capture a `sample` stacks-shot of the stuck
# process first, so the log shows WHERE it hung (Gatekeeper/trustd vs QEMU).
diagnose_hang() {
  local pid="$1"
  # Boot probes are SUPPOSED to run until timeout (running guest) — diagnosing
  # those prints scary noise on green runs. Only diagnose unexpected stalls.
  [[ "${WITH_TIMEOUT_DIAGNOSE:-1}" == "1" ]] || return 0
  [[ "$(uname -s)" == "Darwin" ]] || return 0
  echo "--- hang diagnostics for pid $pid ---" >&2
  ps -p "$pid" -o pid,ppid,stat,etime,command >&2 2>/dev/null || true
  if command -v sample >/dev/null 2>&1; then
    sample "$pid" 3 -file "${TMPDIR:-/tmp}/smoke-hang.sample.txt" >/dev/null 2>&1 || true
    head -60 "${TMPDIR:-/tmp}/smoke-hang.sample.txt" >&2 2>/dev/null || true
  fi
  echo "--- end hang diagnostics ---" >&2
}
with_timeout() {
  local t="$1"; shift
  "$@" &
  local pid=$!
  ( sleep "$t"
    if kill -0 "$pid" 2>/dev/null; then
      diagnose_hang "$pid"
      kill -9 "$pid" 2>/dev/null
    fi ) &
  local killer=$!
  local rc=0
  wait "$pid" 2>/dev/null || rc=$?
  kill "$killer" 2>/dev/null || true
  wait "$killer" 2>/dev/null || true
  return "$rc"
}

# Native emulator for this host. Nothing else is executed, ever.
# Resolved via get-host-arch.sh: on Windows the MSYS2 runtime can be an
# x86_64 build running under emulation, so `uname -m` reports the
# runtime, not the host CPU; $MSYSTEM names the real target env there.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOST_ARCH="$("${SCRIPT_DIR}/get-host-arch.sh")"
case "$HOST_ARCH" in
  arm64|aarch64) NATIVE="$BIN/qemu-system-aarch64" ;;
  *) NATIVE="$BIN/qemu-system-x86_64" ;;
esac
[[ -x "$NATIVE" ]] || NATIVE="$NATIVE.exe"
[[ -x "$NATIVE" ]] || fail "missing native emulator for $HOST_ARCH"
IMG="$BIN/qemu-img"
[[ -x "$IMG" ]] || IMG="$IMG.exe"

if [[ "$(uname -s)" == "Darwin" ]]; then
  # Drop any quarantine bits from the downloaded/built tree; they force a
  # (sometimes stalling) Gatekeeper assessment on first exec.
  xattr -cr "$DIR" 2>/dev/null || true
  # Synchronous Gatekeeper assessment as a diagnostic: if THIS hangs, the
  # stall is Apple's trust stack, not QEMU. Bounded so it can't hang the job.
  echo "==> spctl assess (diagnostic, bounded 60s)"
  with_timeout 60 spctl -a -t exec -vv "$NATIVE" || echo "note: spctl assess rc=$? (nonzero = assessment issue)"
fi

echo "==> $NATIVE --version"
ver_out="$(with_timeout 120 "$NATIVE" --version)" || fail "$NATIVE --version failed (rc=$?)"
echo "$ver_out"
if [[ -n "${QEMU_VERSION:-}" ]]; then
  grep -q "$QEMU_VERSION" <<<"$ver_out" || fail "version mismatch (want $QEMU_VERSION)"
fi

echo "==> accel help"
accel_out="$(with_timeout 120 "$NATIVE" -accel help)" || fail "$NATIVE -accel help failed (rc=$?)"
grep -Ei 'tcg|kvm|hvf|whpx' <<<"$accel_out" || fail "no accel backend listed"

if [[ "$NATIVE" == *"aarch64"* ]]; then
  echo "==> aarch64 -M help"
  m_out="$(with_timeout 120 "$NATIVE" -M help)" || fail "aarch64 -M help failed (rc=$?)"
  grep -q virt <<<"$m_out" || fail "aarch64 missing virt machine"
fi

if [[ -x "$IMG" ]]; then
  echo "==> qemu-img create/info"
  rm -f ./portable-smoke.qcow2
  with_timeout 120 "$IMG" create -f qcow2 "${TMPDIR:-/tmp}/portable-smoke.qcow2" 64M \
    || fail "qemu-img create failed (rc=$?)"
  info_out="$(with_timeout 120 "$IMG" info "${TMPDIR:-/tmp}/portable-smoke.qcow2")" \
    || fail "qemu-img info failed (rc=$?)"
  grep -q qcow2 <<<"$info_out" || fail "qcow2 probe failed"
fi

echo "==> firmware presence (share/qemu on Unix, share on Windows)"
FWDIR=""
if [[ -d "$DIR/share/qemu" ]]; then FWDIR="$DIR/share/qemu"
elif [[ -d "$DIR/share" ]]; then FWDIR="$DIR/share"
else fail "missing $DIR/share[/qemu]"; fi

# Every firmware descriptor must resolve its executable and
# nvram-template to files in the tree (QEMU 11.2 dropped
# edk2-i386-vars.fd upstream while x86_64 descriptors still referenced
# it; packaging backfills it, see ensure-edk2-i386-vars.py).
python3 "${SCRIPT_DIR}/check-firmware-descriptors.py" "$FWDIR" \
  || fail "firmware descriptor integrity check failed"

echo "==> headless boot probe, native emulator (TCG, expect timeout=guest ran)"
# Expected to time out: diagnostics stay off for this call.
export WITH_TIMEOUT_DIAGNOSE=0
if [[ "$NATIVE" == *"x86_64"* ]]; then
  [[ -f "$FWDIR/bios-256k.bin" ]] || fail "missing bios-256k.bin"
  set +e
  with_timeout 15 "$NATIVE" -display none -accel tcg -m 256 \
    -bios "$FWDIR/bios-256k.bin" -nic none -nographic -snapshot
  rc=$?
  set -e
  [[ $rc -eq 124 || $rc -eq 137 ]] \
    || fail "SeaBIOS boot probe exited rc=$rc (expected timeout: guest ran)"
  # Boot the EDK2 pair the x86_64 descriptor actually references:
  # CODE read-only pflash plus a writable copy of its VARS template
  # (filenames parsed from 60-edk2-x86_64.json, not hardcoded, so a
  # future upstream rename is followed). SeaBIOS alone would never
  # exercise the UEFI path the descriptors describe.
  edk2_desc="$FWDIR/firmware/60-edk2-x86_64.json"
  [[ -f "$edk2_desc" ]] || fail "missing $edk2_desc"
  edk2_names="$(python3 -c 'import json,sys
with open(sys.argv[1], encoding="utf-8") as f:
    m = json.load(f)["mapping"]
print(m["executable"]["filename"], m["nvram-template"]["filename"])' "$edk2_desc")" \
    || fail "cannot parse $edk2_desc"
  # Native Win32 python3 emits CRLF; command substitution keeps the
  # trailing CR, which would otherwise stick to the last filename.
  edk2_names="${edk2_names//$'\r'/}"
  read -r edk2_code_name edk2_vars_name <<<"$edk2_names"
  [[ -n "$edk2_code_name" && -n "$edk2_vars_name" \
    && -f "$FWDIR/$edk2_code_name" && -f "$FWDIR/$edk2_vars_name" ]] \
    || fail "EDK2 CODE/VARS named by $edk2_desc missing in $FWDIR"
  edk2_vars_copy="$(mktemp "${TMPDIR:-/tmp}/portable-smoke-edk2-vars.XXXXXX")" \
    || fail "cannot allocate temp VARS file"
  cp "$FWDIR/$edk2_vars_name" "$edk2_vars_copy" \
    || { rm -f "$edk2_vars_copy"; fail "cannot copy VARS template $edk2_vars_name"; }
  # The native Win32 binary needs Win32 paths inside the comma-nested
  # file= options; MSYS2 does not reliably convert those.
  edk2_code_arg="$FWDIR/$edk2_code_name"
  edk2_vars_arg="$edk2_vars_copy"
  if command -v cygpath >/dev/null 2>&1; then
    edk2_code_arg="$(cygpath -m "$edk2_code_arg")"
    edk2_vars_arg="$(cygpath -m "$edk2_vars_arg")"
  fi
  set +e
  with_timeout 15 "$NATIVE" -display none -accel tcg -m 256 -M q35 \
    -nic none -nographic -snapshot \
    -drive "if=pflash,format=raw,readonly=on,file=$edk2_code_arg" \
    -drive "if=pflash,format=raw,file=$edk2_vars_arg"
  rc=$?
  set -e
  rm -f "$edk2_vars_copy"
else
  [[ -f "$FWDIR/edk2-aarch64-code.fd" ]] || fail "missing edk2-aarch64-code.fd"
  set +e
  with_timeout 20 "$NATIVE" -display none -accel tcg -m 256 -M virt \
    -drive if=pflash,format=raw,readonly=on,file="$FWDIR/edk2-aarch64-code.fd" \
    -nic none -nographic -snapshot
  rc=$?
  set -e
fi
[[ $rc -eq 124 || $rc -eq 137 ]] \
  || fail "boot probe exited rc=$rc (expected timeout: guest ran)"

echo "==> VNC DES proof (RFB handshake with real DES-encrypted challenge)"
# Full proof that DES works end-to-end: qemu-vnc-des-probe.py boots the guest with
# a password-protected VNC server, sets the password over QMP/TCP, then acts
# as a real VNC client — reads the 16-byte challenge, DES-encrypts it with the
# password key, and requires auth-OK from the server. The script self-tests
# its DES against the FIPS known-answer vector first, so a failure here
# indicts the QEMU binary, never the test cipher.
PYBIN="$(command -v python3 || command -v python)"
if [[ "$NATIVE" == *"x86_64"* ]]; then
  [[ -f "$FWDIR/bios-256k.bin" ]] || fail "missing bios-256k.bin"
  PROBE_FW=(--bios "$FWDIR/bios-256k.bin")
else
  [[ -f "$FWDIR/edk2-aarch64-code.fd" ]] || fail "missing edk2-aarch64-code.fd"
  PROBE_FW=(--pflash "$FWDIR/edk2-aarch64-code.fd" --machine virt)
fi
with_timeout 90 "$PYBIN" "$SCRIPT_DIR/qemu-vnc-des-probe.py" --qemu "$NATIVE" "${PROBE_FW[@]}" \
  || fail "VNC DES proof failed (rc=$?)"

if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "==> codesign verify"
  codesign --verify --verbose "$NATIVE" || fail "codesign verify failed for $NATIVE"
fi

echo "SMOKE-OK"

#!/usr/bin/env bash
# Build a pinned CPython from source on the jammy sysroot.
# Executed (not sourced) by scripts/build-qemu-linux.sh as a standalone
# subprocess, so its `set -euo pipefail`, EXIT trap, and variables stay
# isolated in the child process and cannot clobber the caller's shell.
# Arg in:  install prefix (default /opt/qemupython)
# Env in:  NPROC (default 4)
# Env out: none — the caller derives the interpreter path as
#          "<prefix>/bin/python3" itself.
#
# Why: QEMU 11.2+ requires Python >= 3.12 to configure (11.1.x accepted
# jammy's 3.10):
#   ERROR: Cannot use '/usr/bin/python3', Python >= 3.12 is required.
# Moving the base image to Ubuntu 24.04 would fix that but raise the
# shipped glibc floor 2.35 -> 2.39, so build CPython against jammy
# instead (same trick as the pinned crypto deps). Python is
# build-time only: QEMU binaries do not link it and it is not shipped,
# so the 2.35 floor is unaffected.
#
# The interpreter is used by absolute path (--python in
# build-qemu-linux.sh). PATH is not modified and nothing is pip-installed
# into it: QEMU's mkvenv bootstraps its vendored meson (and the PyPI
# tooling wheels) into its own venv from this interpreter, so the
# pinned toolchain is never mutated after the SHA256 check.
#
# Pinned by SHA256, fails closed on mismatch. Bump PYTHON_VER /
# PYTHON_SHA together (tarball + hash from python.org).
#
# Deps: libssl-dev (added in build-qemu-linux.sh's apt list) is the one
# non-stock dependency — mkvenv fetches tooling from PyPI over HTTPS
# and needs _ssl/_hashlib; zlib1g-dev/libffi-dev were already there.
# Optional CPython modules (readline, sqlite3, bz2, lzma, tk) are
# deliberately not built: headless configure/mkvenv/meson never import
# them, and skipping their -dev packages keeps the build lean.
set -euo pipefail

PYTHON_VER="3.12.16"
PYTHON_SHA="710c3e75dac8b2f258d9cd0f76e5c4c2e9175fac9e249c98901552f7cf33b7dd"
PYTHON_PREFIX="${1:-/opt/qemupython}"
PY_BIN="${PYTHON_PREFIX}/bin/python3"

# Idempotency guard: a local re-run in a persistent container/runner
# reuses an already-installed interpreter of exactly this version with
# the modules mkvenv needs, instead of recompiling CPython. A version
# bump (PYTHON_VER) or a broken/partial install falls through to a
# rebuild, which overwrites the prefix via `make install`.
if [[ -x "${PY_BIN}" ]] \
   && "${PY_BIN}" -c 'import sys; sys.exit(0 if sys.version_info[:3] == tuple(int(x) for x in sys.argv[1].split(".")) else 1)' "${PYTHON_VER}" 2>/dev/null \
   && "${PY_BIN}" -c 'import ssl, tomllib, venv' 2>/dev/null; then
  echo "==> Pinned CPython ${PYTHON_VER} already installed (${PY_BIN}), skipping build"
  exit 0
fi

echo "==> Building pinned CPython ${PYTHON_VER} (QEMU 11.2+ needs Python >= 3.12)"

# Scratch tree lives outside the workspace and is removed by the EXIT
# trap on both success and failure (this script is a subprocess, so the
# trap fires as soon as it ends). The installed prefix is outside it and
# intentionally kept: QEMU build rules invoke the interpreter by
# absolute path for the rest of the build.
PYWORK="$(mktemp -d)"
trap 'rm -rf "${PYWORK:-}"' EXIT

# Atomic download: fetch to a .tmp name and rename only on success, so
# a truncated transfer can never be mistaken for the pinned tarball.
curl -fSL -o "${PYWORK}/Python-${PYTHON_VER}.tgz.tmp" \
  "https://www.python.org/ftp/python/${PYTHON_VER}/Python-${PYTHON_VER}.tgz"
mv "${PYWORK}/Python-${PYTHON_VER}.tgz.tmp" "${PYWORK}/Python-${PYTHON_VER}.tgz"
echo "${PYTHON_SHA}  ${PYWORK}/Python-${PYTHON_VER}.tgz" | sha256sum -c - \
  || { echo "ERROR: checksum mismatch for Python-${PYTHON_VER}.tgz (want $PYTHON_SHA)" >&2; exit 1; }

tar -xzf "${PYWORK}/Python-${PYTHON_VER}.tgz" -C "$PYWORK"
( cd "${PYWORK}/Python-${PYTHON_VER}" && \
  ./configure --prefix="$PYTHON_PREFIX" --disable-test-modules && \
  make -j"${NPROC:-4}" && make install )

# Fail fast with a clear message if the interpreter does not meet
# QEMU's floor or lacks modules mkvenv needs: ssl (PyPI fetch),
# tomllib (pythondeps.toml, stdlib in 3.12), venv (mkvenv's pyvenv).
"${PY_BIN}" -c 'import sys; sys.exit(0 if sys.version_info >= (3, 12) else 1)' \
  || { echo "ERROR: pinned CPython ${PYTHON_VER} does not satisfy >= 3.12" >&2; exit 1; }
"${PY_BIN}" -c 'import ssl, tomllib, venv' \
  || { echo "ERROR: pinned CPython ${PYTHON_VER} missing ssl/tomllib/venv (needed by QEMU mkvenv)" >&2; exit 1; }
echo "==> Build Python: $("${PY_BIN}" --version) (${PY_BIN})"

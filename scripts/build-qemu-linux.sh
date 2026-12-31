#!/usr/bin/env bash
# Linux portable build (runs inside ubuntu:22.04 container for glibc 2.35 floor).
# Env: QEMU_VERSION, TARGETS_MODE (native|both|all), PREFIX, SRC_DIR, BUILD_DIR, STAGE_DIR
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "${SCRIPT_DIR}/build-qemu-common.sh"

SRC_DIR="${SRC_DIR:-$PWD/qemu-${QEMU_VERSION:?set QEMU_VERSION}}"
BUILD_DIR="${BUILD_DIR:-$PWD/build}"
STAGE_DIR="${STAGE_DIR:-$PWD/stage}"

echo "==> Installing Linux build deps (ubuntu:22.04, glibc 2.35 floor)"
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends \
  bash bc bison bzip2 ca-certificates ccache file \
  binutils cmake flex gcc g++ git libc6-dev \
  libcapstone-dev libcbor-dev libffi-dev libglib2.0-dev libpixman-1-dev \
  libslirp-dev libsdl2-dev libusb-1.0-0-dev libseccomp-dev libcap-ng-dev \
  libncurses-dev \
  libgnutls28-dev nettle-dev \
  libfdt-dev device-tree-compiler \
  libgmp-dev libidn2-dev libp11-kit-dev libtasn1-6-dev libunistring-dev \
  libssl-dev \
  zlib1g-dev m4 make ninja-build pkgconf python3 \
  tar xz-utils curl patchelf
# NOTE: m4 is for the pinned nettle source build (asm generation), not QEMU.
# NOTE: libssl-dev is for the pinned CPython source build in
# scripts/build-python-linux.sh (_ssl for QEMU mkvenv's PyPI fetch).
# System python3 is the only Python package installed, and only for the
# package step (fresh shell, plain 3.10-compatible stdlib for
# scrub-qemu-firmware.py). QEMU itself is configured with the pinned
# 3.12 interpreter below, whose mkvenv bootstraps the vendored meson —
# so no distro meson, and no system pip/venv/setuptools/wheel/tomli
# (3.12's stdlib tomllib parses pythondeps.toml).

# Pinned CPython >= 3.12 for QEMU 11.2+ configure (jammy ships 3.10).
# Run as a subprocess (not sourced) so its traps/vars stay isolated;
# it is idempotent, so local re-runs reuse an existing install. Runs
# with plain gcc, before ccache is wired up.
PYTHON_PREFIX="${PYTHON_PREFIX:-/opt/qemupython}"
bash "${SCRIPT_DIR}/build-python-linux.sh" "${PYTHON_PREFIX}"
QEMU_PYTHON="${PYTHON_PREFIX}/bin/python3"

if command -v ccache >/dev/null 2>&1; then
  export CC="ccache gcc" CXX="ccache g++"
  ccache --zero-stats || true
fi

echo "==> Building pinned crypto deps (gnutls/nettle newer than jammy)"
# shellcheck disable=SC1091
source "${SCRIPT_DIR}/build-deps-linux.sh"

echo "==> Configuring (${TARGETS_MODE})"
rm -rf "$BUILD_DIR"
mkdir -p "$BUILD_DIR"
cd "$BUILD_DIR"
qemu_configure "$SRC_DIR" --python="${QEMU_PYTHON}" \
  --enable-kvm --enable-tcg --enable-virtfs --enable-sdl \
  --enable-gnutls --enable-nettle 2>&1 | tee configure.log
# NOTE: nettle OR gcrypt (meson errors if both are enabled) — nettle here
# because Ubuntu 22.04 ships nettle 3.7.x with intact headers. macOS/Windows use
# gcrypt (their nettle is 4.0, which removed sha.h/md5.h that QEMU 11.1.1
# needs). DES works via either backend; the VNC smoke proof covers both.

echo "==> Verifying crypto backends (VNC password needs DES via nettle)"
verify_crypto nettle

echo "==> Building (-j${NPROC})"
make -j"${NPROC}"

echo "==> Installing to DESTDIR=${STAGE_DIR}"
make install DESTDIR="${STAGE_DIR}"

echo "==> Verifying firmware blobs"
ls "${STAGE_DIR}${PREFIX}/share/qemu/bios-256k.bin"
ls "${STAGE_DIR}${PREFIX}/share/qemu/" | grep -E 'edk2|vgabios' || true
command -v ccache >/dev/null 2>&1 && ccache --show-stats || true
echo "Linux build OK"

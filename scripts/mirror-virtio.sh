#!/usr/bin/env bash
# Mirror the virtio-win driver ISO for offline/headless Windows installs.
# Usage: bash scripts/mirror-virtio.sh [out-dir]
#  - Source: rsync://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso
#    (HTTPS fallback when rsync is unavailable or fails).
#  - Verifies: `file` magic (ISO 9660) + size floor + sha256sum sidecar.
#  - Output: <out-dir>/virtio-win.iso, virtio-win.iso.sha256, SOURCES.txt
# Does NOT publish — see .github/workflows/mirror-drivers.yml.
set -euo pipefail

OUT_DIR="${1:-${DIST_DIR:-$PWD/dist/drivers}}"
RSYNC_SRC="${VIRTIO_RSYNC_SRC:-rsync://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso}"
HTTPS_SRC="${VIRTIO_HTTPS_SRC:-https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso}"
MIN_BYTES="${VIRTIO_MIN_BYTES:-10000000}" # ~10MB floor; real ISO is hundreds of MB

mkdir -p "$OUT_DIR"
OUT="$OUT_DIR/virtio-win.iso"

echo "==> fetching virtio-win.iso -> $OUT"
if command -v rsync >/dev/null 2>&1; then
  if ! rsync -avL "$RSYNC_SRC" "$OUT"; then
    echo "warn: rsync failed, falling back to HTTPS" >&2
    curl -fSL -o "$OUT" "$HTTPS_SRC"
  fi
else
  curl -fSL -o "$OUT" "$HTTPS_SRC"
fi

echo "==> magic + size check"
if ! command -v file >/dev/null 2>&1; then
  echo "error: 'file' command not found" >&2; exit 1
fi
MAGIC="$(file -b "$OUT")"
echo "file: $MAGIC"
case "$MAGIC" in
  *ISO\ 9660*) ;;
  *) echo "error: not an ISO 9660 image: $MAGIC" >&2; exit 1 ;;
esac
SIZE="$(wc -c < "$OUT" | tr -d ' ')"
echo "size: $SIZE bytes (min $MIN_BYTES)"
if [[ "$SIZE" -lt "$MIN_BYTES" ]]; then
  echo "error: ISO suspiciously small ($SIZE < $MIN_BYTES)" >&2; exit 1
fi

echo "==> sha256"
if command -v sha256sum >/dev/null 2>&1; then
  ( cd "$OUT_DIR" && sha256sum virtio-win.iso > virtio-win.iso.sha256 )
elif command -v shasum >/dev/null 2>&1; then
  ( cd "$OUT_DIR" && shasum -a 256 virtio-win.iso > virtio-win.iso.sha256 )
else
  echo "error: no sha256sum/shasum found" >&2; exit 1
fi
cat "$OUT_DIR/virtio-win.iso.sha256"

{
  echo "virtio-win.iso"
  echo "rsync_src=$RSYNC_SRC"
  echo "https_src=$HTTPS_SRC"
  echo "mirrored_utc=$(date -u +%FT%TZ)"
  echo "size_bytes=$SIZE"
  cat "$OUT_DIR/virtio-win.iso.sha256"
} > "$OUT_DIR/SOURCES.txt"

# Pin the stable build to the ISO actually mirrored: the listing is scraped
# once, and the top versioned candidate must match the download (same byte
# size and identical leading 1 MiB) before its build number is recorded.
# (Upstream CHECKSUM covers RPMs only, so the ISO itself is spot-checked.)
# Any mismatch — e.g. a stable-virtio promotion mid-mirror — records no
# build, and the notes step falls back to a link-only snippet.
UA="${VIRTIO_UA:-lab-qemu-portable-ci/1.0}"
LISTING_URL="${VIRTIO_LISTING_URL:-https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/}"
BASE_URL="${LISTING_URL%/}"
LISTING_HTML="$(curl -fsSL --max-time 30 -A "$UA" "$LISTING_URL" 2>/dev/null || true)"
STABLE_BUILD="$(printf '%s' "$LISTING_HTML" \
  | grep -oE 'virtio-win-0\.1\.[0-9]+\.iso' \
  | sed -E 's/.*0\.1\.([0-9]+)\.iso/\1/' \
  | sort -n | tail -n1 || true)"
RANGE_FILE="$OUT_DIR/.range.bin"
trap 'rm -f "$RANGE_FILE"' EXIT
if [[ -n "${STABLE_BUILD:-}" ]]; then
  VISO="virtio-win-0.1.${STABLE_BUILD}.iso"
  # -L: versioned ISOs redirect into archive-virtio; without it HEAD reads
  # the 302 response length instead of the ISO size.
  UP_SIZE="$(curl -fsSLI --max-time 30 -A "$UA" "${BASE_URL}/${VISO}" 2>/dev/null \
    | grep -i '^content-length:' | tail -n1 | tr -d '\r' | awk '{print $2}' || true)"
  VERIFIED="0"
  # --max-filesize: a server ignoring Range must not stream hundreds of MiB.
  if [[ -n "${UP_SIZE:-}" && "$UP_SIZE" == "$SIZE" ]] \
    && curl -fsSL --max-time 60 --max-filesize 2097152 -A "$UA" -r 0-1048575 \
      -o "$RANGE_FILE" "${BASE_URL}/${VISO}" 2>/dev/null \
    && [[ "$(wc -c < "$RANGE_FILE" | tr -d ' ')" == "1048576" ]] \
    && cmp -s "$RANGE_FILE" <(head -c 1048576 "$OUT"); then
    VERIFIED="1"
  fi
  rm -f "$RANGE_FILE"
  if [[ "$VERIFIED" == "1" ]]; then
    echo "stable_build=${STABLE_BUILD}" >> "$OUT_DIR/SOURCES.txt"
    echo "stable build: 0.1.${STABLE_BUILD} (size + leading-bytes verified)"
  else
    echo "warn: versioned candidate ${VISO} failed verification; not recording stable_build" >&2
  fi
else
  echo "warn: could not determine stable build from listing" >&2
fi

echo "mirror OK: $OUT"
ls -lh "$OUT_DIR"

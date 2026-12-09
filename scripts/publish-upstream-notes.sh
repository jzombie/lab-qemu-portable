#!/usr/bin/env bash
# Publish the pure upstream release note as a release asset.
# Usage: publish-upstream-notes.sh <upstream-dir> <dist-dir>
# Copies <upstream-dir>/upstream-notes-bare.md to
# <dist-dir>/upstream-release-notes.md when present and non-empty;
# otherwise does nothing.
# Best-effort by design: a missing bare file (skipped/failed fetch) is not
# an error, so this step never fails a release. Run it before checksumming
# / attaching dist/* so the asset is covered by SHA256SUMS.txt (qemu/wimlib).
set -euo pipefail

[[ $# -eq 2 && -n "${1:-}" && -n "${2:-}" ]] \
  || { echo "usage: $0 <upstream-dir> <dist-dir>" >&2; exit 2; }
UPSTREAM_DIR="$1"; DIST_DIR="$2"
BARE="upstream-notes-bare.md"
ASSET="upstream-release-notes.md"

if [[ -s "$UPSTREAM_DIR/$BARE" ]]; then
  [[ -d "$DIST_DIR" ]] \
    || { echo "error: dist directory does not exist: $DIST_DIR" >&2; exit 2; }
  cp "$UPSTREAM_DIR/$BARE" "$DIST_DIR/$ASSET"
  echo "published $DIST_DIR/$ASSET ($(wc -c < "$DIST_DIR/$ASSET") bytes)" >&2
else
  echo "no $BARE in $UPSTREAM_DIR; skipping $ASSET" >&2
fi

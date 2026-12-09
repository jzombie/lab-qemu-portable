#!/usr/bin/env bash
# Fetch upstream release notes for the already-resolved version.
# Usage:
#   fetch-upstream-notes.sh qemu <X.Y.Z> [--out FILE] [--bare-out FILE] [--strict]
#   fetch-upstream-notes.sh wimlib <X.Y.Z> [--tarball FILE] [--out FILE] [--bare-out FILE] [--strict]
#   fetch-upstream-notes.sh virtio [--build NNN] [--out FILE] [--bare-out FILE] [--strict]
#
# qemu:   canonical notes live on the wiki (ChangeLog/M.m, linked from
#         qemu.org/download "changes"). There is no ChangeLog in the source
#         tree, so we fetch wikitext via the wiki API (api.php bypasses the
#         Anubis browser check that blocks plain page scrapes) and convert
#         it with scripts/upstream-notes-convert.py.
# wimlib: canonical notes are NEWS.md *inside the source tarball*. We extract
#         just the "## Version <ver>" section from the tarball so notes match
#         the built source. An explicit --tarball is a provenance contract:
#         it never falls back to the network. The implicit fallback (no
#         tarball found) uses the immutable per-version tag, never master.
# virtio: the mirrored virtio-win.iso ships no changelog, but upstream
#         publishes per-build notes as GitHub releases on
#         virtio-win/kvm-guest-drivers-windows (mmXXX tags, "bNNN" build
#         names). We read the stable build number from the versioned
#         virtio-win-0.1.NNN.iso filename in the fedorapeople stable-virtio
#         listing and match it to the release named bNNN (or whose body cites
#         0.1-NNN). Test seams: VIRTIO_LISTING_FILE / VIRTIO_RELEASES_FILE
#         override single sources with fixtures; VIRTIO_PAGES_DIR (containing
#         page-*.json) exercises the multi-page merge path offline.
#         QEMU_JSON_FILE (a saved wiki api.php payload) exercises the QEMU
#         conversion path offline.
#
# --out carries the wrapped snippet for release bodies (own H2 header plus
# Source/provenance lines around the converted upstream text). --bare-out
# carries only the pure upstream note (converted body, full length, no
# header/Source/truncation-notice filler) for re-presentation elsewhere and
# is written only when the upstream conversion succeeds; link-only fallback
# stubs never produce a bare file.
#
# Best-effort by design: on fetch failure we emit a snippet with just the
# source link and exit 0, so a missing upstream page never blocks a release.
# Pass --strict to exit non-zero instead (useful for local verification).
# Runs in seconds in the resolve job, i.e. *before* the multi-hour matrix,
# so notes can be previewed/verified cheaply:
#   bash scripts/fetch-upstream-notes.sh qemu 11.1.4 --out /tmp/notes.md
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONVERT="$SCRIPT_DIR/upstream-notes-convert.py"
MAX_CHARS=14000
BARE_MAX_CHARS=500000
UA="lab-qemu-portable-ci/1.0"
VIRTIO_LISTING_URL="${VIRTIO_LISTING_URL:-https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/}"
VIRTIO_API_BASE="${VIRTIO_API_BASE:-https://api.github.com/repos/virtio-win/kvm-guest-drivers-windows}"
VIRTIO_RELEASES_PAGE="https://github.com/virtio-win/kvm-guest-drivers-windows/releases"

usage() { echo "usage: $0 qemu|wimlib|virtio [args] [--out FILE] [--bare-out FILE] [--strict]" >&2; }

[[ $# -ge 1 ]] || { usage; exit 2; }
KIND="$1"; shift

case "$KIND" in qemu|wimlib|virtio) ;;
  *) usage; echo "error: kind must be qemu|wimlib|virtio, got '$KIND'" >&2; exit 2 ;;
esac

OUT=""; BARE_OUT=""; STRICT="0"; NO_SCRAPE="0"
if [[ "$KIND" == "virtio" ]]; then
  BUILD_HINT=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --build)
        [[ $# -ge 2 && -n "${2:-}" ]] || { usage; echo "error: --build needs a value" >&2; exit 2; }
        [[ "$2" =~ ^[0-9]+$ ]] || { usage; echo "error: --build must be numeric, got '$2'" >&2; exit 2; }
        BUILD_HINT="$2"; shift 2 ;;
      --no-scrape)
        NO_SCRAPE="1"; shift ;;
      --out)
        [[ $# -ge 2 && -n "${2:-}" ]] || { usage; echo "error: --out needs a value" >&2; exit 2; }
        OUT="$2"; shift 2 ;;
      --bare-out)
        [[ $# -ge 2 && -n "${2:-}" ]] || { usage; echo "error: --bare-out needs a value" >&2; exit 2; }
        BARE_OUT="$2"; shift 2 ;;
      --strict) STRICT="1"; shift ;;
      --stdout) OUT=""; shift ;;
      *) usage; echo "error: unknown arg: $1" >&2; exit 2 ;;
    esac
  done
else
  [[ $# -ge 1 && -n "${1:-}" ]] || { usage; exit 2; }
  VER="$1"; shift
  [[ "$VER" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?([.-][A-Za-z0-9]+)*$ ]] \
    || { usage; echo "error: version must be X.Y[.Z][-suffix], got '$VER'" >&2; exit 2; }

  TARBALL=""; TARBALL_EXPLICIT="0"
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --tarball)
        [[ $# -ge 2 && -n "${2:-}" ]] || { usage; echo "error: --tarball needs a value" >&2; exit 2; }
        TARBALL="$2"; TARBALL_EXPLICIT="1"; shift 2 ;;
      --out)
        [[ $# -ge 2 && -n "${2:-}" ]] || { usage; echo "error: --out needs a value" >&2; exit 2; }
        OUT="$2"; shift 2 ;;
      --bare-out)
        [[ $# -ge 2 && -n "${2:-}" ]] || { usage; echo "error: --bare-out needs a value" >&2; exit 2; }
        BARE_OUT="$2"; shift 2 ;;
      --strict) STRICT="1"; shift ;;
      --stdout) OUT=""; shift ;;
      *) usage; echo "error: unknown arg: $1" >&2; exit 2 ;;
    esac
  done
fi

fail_soft() { # fail_soft <message>
  echo "warning: $1" >&2
  if [[ "$STRICT" == "1" ]]; then exit 1; fi
  return 0
}

WORKDIR="$(mktemp -d)"
STAGE_FILE=""
trap 'rm -rf "$WORKDIR"; [ -n "$STAGE_FILE" ] && rm -f "$STAGE_FILE"; true' EXIT

# validate_out_dirs: fail fast (exit 2, before any network or conversion
# work) when --out/--bare-out point into a nonexistent directory, so a bad
# --out path can never exit 2 after --bare-out was already written to disk.
validate_out_dirs() {
  local dir
  if [[ -n "$OUT" ]]; then
    dir="$(dirname "$OUT")"
    [[ -n "$dir" && -d "$dir" ]] \
      || { echo "error: --out directory does not exist: $dir" >&2; exit 2; }
  fi
  if [[ -n "$BARE_OUT" ]]; then
    dir="$(dirname "$BARE_OUT")"
    [[ -n "$dir" && -d "$dir" ]] \
      || { echo "error: --bare-out directory does not exist: $dir" >&2; exit 2; }
  fi
}

# emit_to <content-file> <dest>: atomically write content to dest. Staging
# lives in the destination directory (same filesystem, so mv is an atomic
# rename) and is tracked for EXIT-trap cleanup, so an interrupted run can
# never leak a partial file at the destination.
emit_to() {
  local src="$1" dest="$2" dir
  dir="$(dirname "$dest")"
  [[ -n "$dir" && -d "$dir" ]] \
    || { echo "error: destination directory does not exist: $dir" >&2; exit 2; }
  STAGE_FILE="$(mktemp "$dir/.notes.XXXXXX")"
  cat "$src" > "$STAGE_FILE"
  mv -f "$STAGE_FILE" "$dest"
  STAGE_FILE=""
  echo "wrote $dest ($(wc -c < "$dest") bytes)" >&2
}

# emit_file <content-file>: print assembled snippet to stdout or atomically
# to $OUT (single staging path via emit_to).
emit_file() {
  local src="$1"
  if [[ -z "$OUT" ]]; then
    cat "$src"
    return 0
  fi
  emit_to "$src" "$OUT"
}

validate_out_dirs

qemu_notes() {
  local ver="$1" mm mm_enc url api tmp_json tmp_body tmp_bare wrap
  # Strip pre-release suffixes first: 10.0.0-rc1 -> 10.0, never ChangeLog/10.0-rc1.
  mm="$(echo "${ver%%[-+]*}" | cut -d. -f1,2)"
  url="https://wiki.qemu.org/ChangeLog/${mm}"
  # Quote the page title for the API; mm is numeric but encode anyway.
  mm_enc="$(python3 -c 'import urllib.parse,sys; print(urllib.parse.quote(sys.argv[1], safe=""))' "$mm")"
  api="https://wiki.qemu.org/api.php?action=parse&page=ChangeLog/${mm_enc}&prop=wikitext&format=json"
  tmp_json="$WORKDIR/qemu.json"; tmp_body="$WORKDIR/qemu.md"; tmp_bare="$WORKDIR/qemu.bare.md"; wrap="$WORKDIR/qemu.wrap"
  # Offline seam: QEMU_JSON_FILE (a saved wiki api.php payload) exercises
  # the conversion path with no network, mirroring the VIRTIO_* seams.
  have_json="0"
  if [[ -n "${QEMU_JSON_FILE:-}" ]]; then
    if cp "${QEMU_JSON_FILE}" "$tmp_json" 2>/dev/null; then have_json="1"; fi
  elif curl -fsSL --max-time 30 -H "User-Agent: ${UA}" "$api" -o "$tmp_json" 2>/dev/null; then
    have_json="1"
  fi
  {
    echo "## Upstream QEMU ${ver} release notes"
    echo
    echo "Source: ${url} (ChangeLog/${mm} covers the ${mm}.x series)"
    echo
    if [[ "$have_json" == "1" ]] \
      && python3 "$CONVERT" qemu "$tmp_json" "$MAX_CHARS" "$url" > "$tmp_body"; then
      cat "$tmp_body"
      if [[ -n "$BARE_OUT" ]]; then
        # Pure upstream note at full length (upstream heading levels kept,
        # no wrapper, no notice).
        if python3 "$CONVERT" qemu "$tmp_json" "$BARE_MAX_CHARS" "$url" bare > "$tmp_bare"; then
          emit_to "$tmp_bare" "$BARE_OUT"
        else
          fail_soft "could not render bare upstream QEMU notes"
        fi
      fi
    else
      fail_soft "upstream QEMU notes unavailable; see ${url}"
      echo "Upstream notes unavailable at build time; see ${url}."
    fi
  } > "$wrap"
  emit_file "$wrap"
}

wimlib_notes() {
  local ver="$1" tarball="$2" explicit="$3"
  local default_tarball="wimlib-${ver}.tar.gz"
  local news_file="" used_tarball="0" tmp_news tmp_body wrap
  if [[ "$explicit" == "0" ]]; then
    tarball="$default_tarball"
  fi
  tmp_news="$WORKDIR/wimlib-news.md"; tmp_body="$WORKDIR/wimlib.md"; tmp_bare="$WORKDIR/wimlib.bare.md"; wrap="$WORKDIR/wimlib.wrap"
  if [[ -n "$tarball" && -f "$tarball" ]]; then
    # -xO (no -z/-j/-J): auto-detects gzip/xz/bzip2 by magic.
    if tar -xOf "$tarball" "wimlib-${ver}/NEWS.md" > "$tmp_news" 2>/dev/null; then
      used_tarball="1"
    elif [[ "$explicit" == "1" ]]; then
      # Explicit tarball is the provenance contract: never substitute
      # mutable upstream text for it. Emit the stub instead.
      fail_soft "NEWS.md not found in explicit ${tarball}; refusing network fallback (provenance)"
      used_tarball="unavailable"
    else
      fail_soft "NEWS.md not found in ${tarball}; falling back to immutable tag source"
    fi
  elif [[ "$explicit" == "1" ]]; then
    fail_soft "explicit --tarball '${tarball}' not found; refusing network fallback (provenance)"
    used_tarball="unavailable"
  else
    fail_soft "tarball '${tarball}' not present; falling back to immutable tag source"
  fi
  if [[ "$used_tarball" == "0" ]]; then
    # Immutable per-version tag source, never mutable master.
    if curl -fsSL --max-time 30 -H "User-Agent: ${UA}" \
      "https://raw.githubusercontent.com/ebiggers/wimlib/v${ver}/NEWS.md" \
      -o "$tmp_news" 2>/dev/null; then
      used_tarball="tag"
    else
      fail_soft "could not fetch wimlib v${ver} NEWS.md and no usable tarball"
      used_tarball="unavailable"
    fi
  fi
  {
    echo "## Upstream wimlib ${ver} release notes"
    echo
    if [[ "$used_tarball" == "1" ]]; then
      echo "Source: $(basename "$tarball") NEWS.md (pinned build source; also at https://wimlib.net/downloads/)"
    elif [[ "$used_tarball" == "tag" ]]; then
      echo "Source: https://github.com/ebiggers/wimlib/blob/v${ver}/NEWS.md (immutable tag; tarball unavailable)"
    else
      echo "Source: https://wimlib.net/downloads/ (note lookup failed)"
    fi
    echo
    if [[ "$used_tarball" != "unavailable" && -s "$tmp_news" ]] \
      && python3 "$CONVERT" wimlib "$tmp_news" "$ver" "$MAX_CHARS" > "$tmp_body"; then
      cat "$tmp_body"
      if [[ -n "$BARE_OUT" ]]; then
        # Pure upstream section at full length (keeps its own header,
        # no wrapper, no notice).
        if python3 "$CONVERT" wimlib "$tmp_news" "$ver" "$BARE_MAX_CHARS" bare > "$tmp_bare"; then
          emit_to "$tmp_bare" "$BARE_OUT"
        else
          fail_soft "could not render bare upstream wimlib notes"
        fi
      fi
    else
      # Single warning: the root failure (missing tarball / failed fetch)
      # was already reported above; only warn here for a present-but-blank
      # or unparseable NEWS.md.
      [[ "$used_tarball" == "unavailable" ]] \
        || fail_soft "no usable '## Version ${ver}' section in NEWS.md"
      echo "Upstream notes unavailable at build time; see https://wimlib.net/downloads/."
    fi
  } > "$wrap"
  emit_file "$wrap"
}

# gh_curl <out-file> <url>: GitHub API only. The token is attached solely
# for https://api.github.com/* and redirects are never followed, so
# credentials cannot leak to third-party hosts.
gh_curl() {
  local out="$1" url="$2"
  case "$url" in
    https://api.github.com/*) ;;
    *) echo "error: gh_curl refuses non-GitHub-API URL" >&2; return 2 ;;
  esac
  if [[ -n "${GH_TOKEN:-${GITHUB_TOKEN:-}}" ]]; then
    curl -fsS --max-time 30 --proto '=https' -H "User-Agent: ${UA}" \
      -H "Authorization: Bearer ${GH_TOKEN:-${GITHUB_TOKEN:-}}" \
      -o "$out" "$url"
  else
    curl -fsS --max-time 30 --proto '=https' -H "User-Agent: ${UA}" \
      -o "$out" "$url"
  fi
}

# dl <out-file> <url>: unauthenticated download (third-party hosts).
dl() {
  curl -fsSL --max-time 30 -H "User-Agent: ${UA}" -o "$1" "$2"
}

# merge_pages <out-file> <page.json...>: concatenate per-page GitHub API
# arrays (each a complete multi-line JSON document) into one array file.
# Exits 3 on empty input so an all-empty fetch never looks successful.
merge_pages() {
  local out="$1"; shift
  python3 - "$out" "$@" <<'EOF' 2>/dev/null
import json, sys
out, ins = sys.argv[1], sys.argv[2:]
items = []
for p in ins:
    d = json.load(open(p, encoding="utf-8"))
    if isinstance(d, list):
        items.extend(d)
    else:
        sys.exit(4)
if not items:
    sys.exit(3)
json.dump(items, open(out, "w"))
EOF
}

virtio_notes() {
  local hint="$1" listing="$WORKDIR/stable.html" rels="$WORKDIR/releases.json"
  local item="$WORKDIR/item.json" tmp_body="$WORKDIR/virtio.md" tmp_bare="$WORKDIR/virtio.bare.md" wrap="$WORKDIR/virtio.wrap"
  local have_listing="0" have_rels="0" pick build tag url page count
  local pages=()
  if [[ "$NO_SCRAPE" == "1" && -z "$hint" ]]; then
    # Fail closed: no pinned build and no live scraping allowed. Skip every
    # network fetch; the stub below carries the source link.
    fail_soft "no pinned virtio build and --no-scrape set; see ${VIRTIO_RELEASES_PAGE}"
  else
    if [[ -n "${VIRTIO_LISTING_FILE:-}" ]]; then
      if cp "${VIRTIO_LISTING_FILE}" "$listing" 2>/dev/null; then have_listing="1"; fi
    elif [[ -n "$hint" ]]; then
      # Build pinned by the caller (mirrored SOURCES.txt): no second scrape,
      # so the notes cannot race a live stable-virtio promotion. Plain
      # download here in any case: never send the GitHub token off-domain.
      have_listing="1"; : > "$listing"
    else
      if dl "$listing" "$VIRTIO_LISTING_URL" 2>/dev/null; then have_listing="1"; fi
    fi
    if [[ "$have_listing" == "0" ]]; then
      fail_soft "could not fetch stable-virtio listing; see ${VIRTIO_RELEASES_PAGE}"
    else
      # No build identity, no release lookup: zero api.github.com traffic.
      if [[ -n "${VIRTIO_RELEASES_FILE:-}" ]]; then
        if cp "${VIRTIO_RELEASES_FILE}" "$rels" 2>/dev/null; then have_rels="1"; fi
      elif [[ -n "${VIRTIO_PAGES_DIR:-}" ]]; then
        # Offline seam: per-page multi-line JSON fixtures, same merge path.
        for f in "${VIRTIO_PAGES_DIR}"/page-*.json; do
          [[ -f "$f" ]] && pages+=("$f")
        done
        if [[ "${#pages[@]}" -gt 0 ]] && merge_pages "$rels" "${pages[@]}"; then
          have_rels="1"
        fi
      else
        for page in 1 2 3; do
          if ! gh_curl "$WORKDIR/page-${page}.json" \
              "${VIRTIO_API_BASE}/releases?per_page=100&page=${page}" 2>/dev/null; then
            break
          fi
          count="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(len(d) if isinstance(d, list) else -1)' \
            "$WORKDIR/page-${page}.json" 2>/dev/null)" || count="-2"
          if [[ "$count" == "-2" || "$count" == "-1" ]]; then
            break # transport/parse error or API error dict
          fi
          pages+=("$WORKDIR/page-${page}.json")
          if [[ "$count" -lt 100 ]]; then
            break # last page
          fi
        done
        if [[ "${#pages[@]}" -gt 0 ]] && merge_pages "$rels" "${pages[@]}"; then
          have_rels="1"
        fi
      fi
      if [[ "$have_rels" == "0" ]]; then
        fail_soft "could not fetch kvm-guest-drivers-windows releases; see ${VIRTIO_RELEASES_PAGE}"
      fi
    fi
  fi
  {
    echo "## Upstream virtio-win driver release notes"
    echo
    if [[ "$have_listing" == "1" && "$have_rels" == "1" ]]; then
      if pick="$(python3 "$CONVERT" virtio-pick "$listing" "$rels" "$item" "$hint")" \
        && [[ -n "$pick" ]]; then
        build="${pick%%|*}"; pick="${pick#*|}"
        tag="${pick%%|*}"; url="${pick#*|}"
        echo "Stable virtio-win 0.1.${build} (upstream build b${build} / ${tag})."
        echo
        echo "Source: ${url:-$VIRTIO_RELEASES_PAGE}"
        echo
        if python3 "$CONVERT" virtio "$item" "$MAX_CHARS" > "$tmp_body"; then
          cat "$tmp_body"
          if [[ -n "$BARE_OUT" ]]; then
            # Pure upstream release body at full length (upstream heading
            # levels kept, no wrapper, no notice).
            if python3 "$CONVERT" virtio "$item" "$BARE_MAX_CHARS" bare > "$tmp_bare"; then
              emit_to "$tmp_bare" "$BARE_OUT"
            else
              fail_soft "could not render bare ${tag} notes"
            fi
          fi
        else
          fail_soft "could not convert ${tag} notes; see ${url:-$VIRTIO_RELEASES_PAGE}"
          echo "Upstream notes unavailable at build time; see ${url:-$VIRTIO_RELEASES_PAGE}."
        fi
      else
        fail_soft "no matching kvm-guest-drivers-windows release found; see ${VIRTIO_RELEASES_PAGE}"
        echo "Upstream notes unavailable at build time; see ${VIRTIO_RELEASES_PAGE}."
        echo "The mirrored ISO is still verified (ISO magic + sha256); only the changelog lookup failed."
      fi
    else
      # Root cause already logged above; emit the stub quietly.
      echo "Upstream notes unavailable at build time; see ${VIRTIO_RELEASES_PAGE}."
      echo "The mirrored ISO is still verified (ISO magic + sha256); only the changelog lookup failed."
    fi
  } > "$wrap"
  emit_file "$wrap"
}

case "$KIND" in
  qemu) qemu_notes "$VER" ;;
  wimlib) wimlib_notes "$VER" "$TARBALL" "$TARBALL_EXPLICIT" ;;
  virtio) virtio_notes "$BUILD_HINT" ;;
esac

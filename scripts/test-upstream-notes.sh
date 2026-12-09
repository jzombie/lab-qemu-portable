#!/usr/bin/env bash
# Offline fixture-driven tests for upstream-notes-convert.py and
# fetch-upstream-notes.sh CLI hardening. No network access.
# Run locally or in CI (seconds): bash scripts/test-upstream-notes.sh
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONVERT="$SCRIPT_DIR/upstream-notes-convert.py"
FETCH="$SCRIPT_DIR/fetch-upstream-notes.sh"

pass=0; fail=0
ok() { pass=$((pass+1)); echo "ok: $1"; }
bad() { fail=$((fail+1)); echo "FAIL: $1" >&2; }

D="$(mktemp -d)"; trap 'rm -rf "$D"' EXIT

# 1. QEMU converter: >128 KiB JSON input (old argv path would E2BIG).
python3 - "$D/big.json" <<'EOF'
import json, sys
pad = "x" * 200000  # > MAX_ARG_STRLEN (131072)
d = {"parse": {"title": "ChangeLog/11.1", "pageid": 1,
     "wikitext": {"*": "# numbered one\n# numbered two\n** nested\noverflow " + pad + "\n"}}}
json.dump(d, open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/big.json" 14000 https://example.invalid/cl 2>"$D/err")"; then
  [[ "$out" == *"1. numbered one"* ]] && ok "qemu ordered list converts" || bad "qemu ordered list: $out"
  if [[ "${#out}" -gt 14000 ]]; then bad "qemu output exceeds cap (${#out})"; else ok "qemu 200KB input under cap (${#out})"; fi
  [[ "$out" == *"_Truncated for length"* ]] && ok "qemu truncation notice present" || bad "qemu missing truncation notice"
else bad "qemu big-JSON convert failed"; fi

# 2. QEMU converter: small input -> no truncation notice, lists/headings OK.
cat > "$D/small.json" <<'EOF'
{"parse": {"title": "ChangeLog/11.1", "pageid": 1, "wikitext": {"*": "= Top =\n# item one\n## sub item\n* bullet\n** nested\n'''bold''' and ''ital'' and '''''both'''''\n{{cleanup|reason=x}}\n[https://example.invalid label]\n"}}}
EOF
if out="$(python3 "$CONVERT" qemu "$D/small.json" 14000 https://example.invalid/cl)"; then
  [[ "$out" == *"## Top"* ]] && ok "qemu heading converts" || bad "qemu heading: $out"
  [[ "$out" == *"1. item one"* ]] && ok "qemu # list converts" || bad "qemu # list: $out"
  [[ "$out" == *"- nested"* ]] && ok "qemu ** nested converts" || bad "qemu nested: $out"
  [[ "$out" == *"***both***"* ]] && ok "qemu bold-italic converts" || bad "qemu bold-italic: $out"
  [[ "$out" != *"{{"* ]] && ok "qemu templates stripped" || bad "qemu template leak"
  [[ "$out" != *"_Truncated"* ]] && ok "qemu no false truncation notice" || bad "qemu false truncation notice"
else bad "qemu small convert failed"; fi

# 3. QEMU converter: >80 KiB output truncation stays char/line aligned.
python3 - "$D/wide.json" <<'EOF'
import json, sys
lines = ["* " + ("é" * 200 + " line %d" % i) for i in range(2000)]  # multibyte
json.dump({"parse": {"title": "t", "pageid": 1,
           "wikitext": {"*": "\n".join(lines)}}}, open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/wide.json" 14000 https://example.invalid/cl)"; then
  python3 -c 'import sys; sys.stdin.read().encode("utf-8").decode("utf-8")' <<<"$out" \
    && ok "qemu truncation is valid UTF-8" || bad "qemu truncation splits UTF-8"
else bad "qemu wide convert failed"; fi

# 4. QEMU converter: missing page -> exit 3.
echo '{"parse": {}}' > "$D/empty.json"
if python3 "$CONVERT" qemu "$D/empty.json" 14000 https://example.invalid/cl 2>/dev/null; then
  bad "qemu missing page should exit 3"
else [[ $? == 3 ]] && ok "qemu missing page exits 3" || bad "qemu missing page wrong exit"; fi

# 5. wimlib converter: CRLF + date-suffixed heading, no duplicate H2.
printf 'prefix\r\n## Version 1.14.5 (2026-01-30)\r\n\r\n- fixed thing\r\n\r\n## Version 1.14.4\r\n\r\n- old\r\n' > "$D/news.md"
if out="$(python3 "$CONVERT" wimlib "$D/news.md" 1.14.5 14000)"; then
  [[ "$out" == *"- fixed thing"* ]] && ok "wimlib CRLF/suffix section found" || bad "wimlib section: $out"
  [[ "$out" != *"## Version"* ]] && ok "wimlib no duplicate H2" || bad "wimlib duplicate H2"
  [[ "$out" != *"- old"* ]] && ok "wimlib stops at next version" || bad "wimlib section bleed"
else bad "wimlib convert failed"; fi

# 6. wimlib converter: missing version -> exit 3.
if python3 "$CONVERT" wimlib "$D/news.md" 9.9.9 14000 2>/dev/null; then
  bad "wimlib missing version should exit 3"
else [[ $? == 3 ]] && ok "wimlib missing version exits 3" || bad "wimlib missing version wrong exit"; fi

# 7. fetch CLI: flags without values -> exit 2 (not unbound-variable crash).
for args in "--tarball" "--out" "qemu 1.2.3 --bogus"; do
  # shellcheck disable=SC2086
  if bash "$FETCH" $args >/dev/null 2>&1; then bad "fetch '$args' should fail"; else
    [[ $? == 2 ]] && ok "fetch '$args' exits 2" || bad "fetch '$args' wrong exit $?"
  fi
done
if bash "$FETCH" wimlib 1.14.5 --tarball "" 2>/dev/null; then bad "empty --tarball should fail"
else [[ $? == 2 ]] && ok "empty --tarball exits 2" || bad "empty --tarball wrong exit $?"; fi
if bash "$FETCH" bogus 1.2.3 2>/dev/null; then bad "bad kind should fail"
else [[ $? == 2 ]] && ok "bad kind exits 2" || bad "bad kind wrong exit $?"; fi
if bash "$FETCH" qemu notaversion 2>/dev/null; then bad "bad version should fail"
else [[ $? == 2 ]] && ok "bad version exits 2" || bad "bad version wrong exit $?"; fi

# 8. fetch wimlib offline via fixture tarball (CRLF NEWS, exact provenance).
mkdir -p "$D/tree/wimlib-1.14.5"
printf '# notes\r\n\r\n## Version 1.14.5\r\n\r\n- tarball fix\r\n' > "$D/tree/wimlib-1.14.5/NEWS.md"
tar czf "$D/wimlib-1.14.5.tar.gz" -C "$D/tree" wimlib-1.14.5 >/dev/null
if out="$(bash "$FETCH" wimlib 1.14.5 --tarball "$D/wimlib-1.14.5.tar.gz" 2>"$D/werr")"; then
  [[ "$out" == *"- tarball fix"* ]] && ok "fetch uses fixture tarball" || bad "fetch tarball: $out"
  [[ "$out" == *"pinned build source"* ]] && ok "fetch cites tarball provenance" || bad "fetch provenance line"
  [[ "$out" != *"## Version 1.14.5"* ]] && ok "fetch omits duplicate H2" || bad "fetch duplicate H2"
else bad "fetch fixture tarball failed"; fi

# 9. fetch wimlib --strict with missing explicit tarball -> exit 1 + warning.
if bash "$FETCH" wimlib 1.14.5 --tarball "$D/nope.tar.gz" --strict >/dev/null 2>"$D/serr"; then
  bad "strict missing tarball should fail"
else
  [[ $? == 1 ]] && ok "strict missing tarball exits 1" || bad "strict missing tarball wrong exit $?"
  grep -q "provenance" "$D/serr" && ok "strict warns provenance" || bad "strict missing provenance warning"
fi

# 10. Atomic write: failed run leaves no partial --out file.
rm -f "$D/atomic.md"
bash "$FETCH" wimlib 9.9.9 --tarball "$D/wimlib-1.14.5.tar.gz" --out "$D/atomic.md" --strict >/dev/null 2>&1 || true
[[ ! -f "$D/atomic.md" ]] && ok "no partial file on failure" || bad "partial file left behind"

# 11. virtio converter: avatar/reaction noise stripped, truncation conditional.
python3 - "$D/vrel.json" <<'EOF'
import json, sys
rel = {
  "tag_name": "mm322", "name": "b302 <--> mm322",
  "html_url": "https://example.invalid/mm322",
  "body": ("## What's Changed\n- netkvm: fix bug by @a in #1\n"
           "- viosock: fix thing by @b in #2\n"
           "[![@a](https://avatars.githubusercontent.com/u/1?s=64&v=4)](https://example.invalid/a)\n"
           "**Full Changelog**: mm321...mm322\n1 person reacted\n")}
json.dump([rel], open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" virtio-pick "$D/vlisting.html" "$D/vrel.json" "$D/vitem.json" 2>/dev/null)"; then
  bad "virtio-pick should fail without listing file"
else [[ $? == 3 ]] && ok "virtio-pick missing listing exits 3" || bad "virtio-pick missing listing wrong exit"; fi
cat > "$D/vlisting.html" <<'EOF'
<html><body>
<a href="virtio-win-0.1.299.iso">virtio-win-0.1.299.iso</a>
<a href="virtio-win-0.1.302.iso">virtio-win-0.1.302.iso</a>
<a href="virtio-win.iso">virtio-win.iso</a>
</body></html>
EOF
if pick="$(python3 "$CONVERT" virtio-pick "$D/vlisting.html" "$D/vrel.json" "$D/vitem.json")"; then
  [[ "$pick" == "302|mm322|https://example.invalid/mm322" ]] && ok "virtio-pick selects newest build ($pick)" || bad "virtio-pick: $pick"
else bad "virtio-pick failed"; fi
if out="$(python3 "$CONVERT" virtio "$D/vitem.json" 14000)"; then
  [[ "$out" == *"- netkvm: fix bug"* ]] && ok "virtio body kept" || bad "virtio body: $out"
  [[ "$out" != *"avatars.githubusercontent"* ]] && ok "virtio avatars stripped" || bad "virtio avatar leak"
  [[ "$out" != *"1 person reacted"* ]] && ok "virtio reactions stripped" || bad "virtio reaction leak"
  [[ "$out" != *"_Truncated"* ]] && ok "virtio no false truncation" || bad "virtio false truncation"
  [[ "$out" == *"Full Changelog"* ]] && ok "virtio compare link kept" || bad "virtio dropped compare link"
else bad "virtio convert failed"; fi

# 12. virtio converter: no match -> exit 3; empty body -> exit 3.
echo '[{"tag_name":"mm300","name":"b280 <--> mm300","html_url":"https://example.invalid/x","body":"- old"}]' > "$D/vrel-nomatch.json"
if python3 "$CONVERT" virtio-pick "$D/vlisting.html" "$D/vrel-nomatch.json" "$D/vitem2.json" 2>/dev/null; then
  bad "virtio-pick no-match should fail"
else [[ $? == 3 ]] && ok "virtio-pick no-match exits 3" || bad "virtio-pick no-match wrong exit"; fi
echo '{"tag_name":"mm322","name":"x","html_url":"https://example.invalid/x","body":"  "}' > "$D/vempty.json"
if python3 "$CONVERT" virtio "$D/vempty.json" 14000 2>/dev/null; then
  bad "virtio empty body should fail"
else [[ $? == 3 ]] && ok "virtio empty body exits 3" || bad "virtio empty body wrong exit"; fi

# 13. fetch virtio end-to-end via fixture seams (no network).
if out="$(VIRTIO_LISTING_FILE="$D/vlisting.html" VIRTIO_RELEASES_FILE="$D/vrel.json" \
    bash "$FETCH" virtio --out "$D/vnotes.md" 2>"$D/verr")"; then
  grep -q "## Upstream virtio-win driver release notes" "$D/vnotes.md" && ok "virtio header" || bad "virtio header"
  grep -q "Stable virtio-win 0.1.302" "$D/vnotes.md" && ok "virtio stable build" || bad "virtio build line"
  grep -q "b302 / mm322" "$D/vnotes.md" && ok "virtio build/tag line" || bad "virtio tag line"
  grep -q "netkvm: fix bug" "$D/vnotes.md" && ok "virtio notes content" || bad "virtio content"
  grep -q "avatars.githubusercontent" "$D/vnotes.md" && bad "virtio avatar leak in fetch" || ok "virtio fetch clean"
else bad "fetch virtio fixture failed"; fi
if out="$(VIRTIO_LISTING_FILE="$D/vlisting.html" VIRTIO_RELEASES_FILE="$D/vrel.json" \
    bash "$FETCH" virtio --build 302 --strict 2>/dev/null)"; then
  [[ "$out" == *"0.1.302"* ]] && ok "virtio --build hint works" || bad "virtio hint: $out"
else bad "fetch virtio --build failed"; fi

# 14. fetch virtio: no match -> link-only fallback; strict -> exit 1.
if VIRTIO_LISTING_FILE="$D/vlisting.html" VIRTIO_RELEASES_FILE="$D/vrel-nomatch.json" \
    bash "$FETCH" virtio --out "$D/vnone.md" 2>/dev/null; then
  grep -q "Upstream notes unavailable" "$D/vnone.md" && ok "virtio fallback snippet" || bad "virtio fallback"
else bad "virtio no-match should exit 0 (best-effort)"; fi
if VIRTIO_LISTING_FILE="$D/vlisting.html" VIRTIO_RELEASES_FILE="$D/vrel-nomatch.json" \
    bash "$FETCH" virtio --strict >/dev/null 2>&1; then
  bad "virtio strict no-match should fail"
else [[ $? == 1 ]] && ok "virtio strict no-match exits 1" || bad "virtio strict wrong exit $?"; fi
if bash "$FETCH" virtio 1.2.3 2>/dev/null; then bad "virtio positional should fail"
else [[ $? == 2 ]] && ok "virtio positional exits 2" || bad "virtio positional wrong exit $?"; fi
if bash "$FETCH" virtio --build abc 2>/dev/null; then bad "virtio bad build should fail"
else [[ $? == 2 ]] && ok "virtio bad --build exits 2" || bad "virtio bad build wrong exit $?"; fi

# 15. QEMU: <pre> blocks with '#'/ '*' lines are code, not lists.
python3 - "$D/pre.json" <<'EOF'
import json, sys
wt = ("Here:\n<pre>\n#include <x>\n# shell comment\n*ptr = 1;\n</pre>\n"
      "After with file='' empty arg.\n\nUse ''fast'' mode.\n"
      "__TOC__\n[[Category:Foo]]\n[[File:a.png|thumb|Cap]]\n"
      "{{code|ls -la}} and {{CVE|2024-1234}} and {{cleanup|x}} done.\n")
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/pre.json" 14000 https://example.invalid/cl)"; then
  [[ "$out" == *"#include <x>"* ]] && ok "qemu pre content kept" || bad "qemu pre: $out"
  [[ "$out" != *$'```\n1. shell comment'* && "$out" != *"1. shell comment"* ]] && ok "qemu pre # not listed" || bad "qemu pre mangled"
  [[ "$out" != *"- ptr"* ]] && ok "qemu pre * not bulleted" || bad "qemu pre star mangled"
  [[ "$out" == *"file=''"* ]] && ok "qemu literal '' untouched" || bad "qemu '' paired: $out"
  [[ "$out" == *"*fast*"* ]] && ok "qemu single-line '' converts" || bad "qemu '' no convert"
  [[ "$out" != *"TOC"* ]] && ok "qemu __TOC__ stripped" || bad "qemu TOC leak"
  [[ "$out" != *"Category"* && "$out" != *"thumb"* ]] && ok "qemu Category/File stripped" || bad "qemu tag leak: $out"
  [[ "$out" == *'`ls -la`'* ]] && ok "qemu {{code}} kept as span" || bad "qemu code template"
  [[ "$out" == *"CVE-2024-1234"* ]] && ok "qemu {{CVE}} kept" || bad "qemu CVE template"
  [[ "$out" != *"cleanup"* ]] && ok "qemu unknown template dropped" || bad "qemu template args leak"
else bad "qemu pre convert failed"; fi

# 16. QEMU: multi-line '' must not pair across paragraphs.
python3 - "$D/quotes.json" <<'EOF'
import json, sys
wt = "First ''\n\nSecond '' paired ''here'' end.\n"
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/quotes.json" 14000 https://example.invalid/cl)"; then
  [[ "$out" == *"First ''"* ]] && ok "qemu '' no cross-paragraph pairing" || bad "qemu pairing: $out"
  [[ "$out" == *"*here*"* ]] && ok "qemu same-line '' converts" || bad "qemu same-line: $out"
else bad "qemu quotes convert failed"; fi

# 17. truncate: max_chars smaller than the notice (no negative slices).
cat > "$D/tiny.py" <<'EOF'
import importlib.util
import os
path = os.path.join(os.environ["CONVERT_DIR"], "upstream-notes-convert.py")
spec = importlib.util.spec_from_loader("uconv", loader=None)
mod = importlib.util.module_from_spec(spec)
exec(compile(open(path, encoding="utf-8").read(), path, "exec"), mod.__dict__)
truncate_chars = mod.truncate_chars
for cap in (0, 1, 10, 40):
    out, trunc = truncate_chars("x" * 500, cap, "\n\n_notice_")
    assert len(out) <= cap, (cap, len(out))
    assert trunc is True
out, trunc = truncate_chars("```\ncode line that is long " + "y" * 200 + "\nmore",
                            100, "\n\n_notice_")
assert "\n```\n\n_notice_" in out, out[-40:]
assert len(out) <= 100, len(out)
print("tiny caps OK")
EOF
if CONVERT_DIR="$SCRIPT_DIR" python3 "$D/tiny.py" 2>&1 | grep -q "tiny caps OK"; then ok "truncate tiny caps + fence close"; else bad "truncate tiny caps"; fi

# 18. virtio-pick: b30 must not match b302; body mentions must not hijack.
python3 - "$D/vcollide.json" <<'EOF'
import json, sys
json.dump([
  {"tag_name": "mm329", "name": "b305 <--> mm329", "html_url": "https://example.invalid/329",
   "body": "fixes regression from 0.1-302, also touches b30\n- x"},
  {"tag_name": "mm3020", "name": "b3020 <--> mm999", "html_url": "https://example.invalid/999",
   "body": "- y"},
  {"tag_name": "mm322", "name": "b302 <--> mm322", "html_url": "https://example.invalid/322",
   "body": "## What's Changed\n- netkvm fix"},
], open(sys.argv[1], "w"))
EOF
cat > "$D/vlisting302.html" <<'EOF'
<a href="virtio-win-0.1.302.iso">virtio-win-0.1.302.iso</a>
EOF
if pick="$(python3 "$CONVERT" virtio-pick "$D/vlisting302.html" "$D/vcollide.json" "$D/vcitem.json")"; then
  [[ "$pick" == "302|mm322|https://example.invalid/322" ]] && ok "virtio word-bound pick ($pick)" || bad "virtio pick hijacked: $pick"
else bad "virtio collide pick failed"; fi
python3 - "$D/vlisting30.html" <<'EOF'
open(__import__("sys").argv[1], "w").write('<a href="virtio-win-0.1.30.iso">x</a>')
EOF
if pick="$(python3 "$CONVERT" virtio-pick "$D/vlisting30.html" "$D/vcollide.json" "$D/vc30.json")"; then
  bad "virtio b30 should not match b302/b305/b3020 ($pick)"
else [[ $? == 3 ]] && ok "virtio b30 no false match" || bad "virtio b30 wrong exit"; fi

# 19. virtio-pick: GitHub rate-limit dict and non-dict elements.
echo '{"message": "API rate limit exceeded", "documentation_url": "https://x"}' > "$D/vrate.json"
if python3 "$CONVERT" virtio-pick "$D/vlisting302.html" "$D/vrate.json" "$D/vr.json" 2>/dev/null; then
  bad "virtio rate-limit dict should exit 3"
else [[ $? == 3 ]] && ok "virtio rate-limit dict exits 3" || bad "virtio rate dict wrong exit"; fi
python3 - "$D/vmixed.json" <<'EOF'
import json, sys
json.dump([None, "junk", 42, {"tag_name": "mm322", "name": "b302 <--> mm322",
  "html_url": "https://example.invalid/322", "body": "- fix"}], open(sys.argv[1], "w"))
EOF
if pick="$(python3 "$CONVERT" virtio-pick "$D/vlisting302.html" "$D/vmixed.json" "$D/vm.json" 2>/dev/null)"; then
  [[ "$pick" == "302|mm322|"* ]] && ok "virtio skips non-dict elements" || bad "virtio mixed: $pick"
else bad "virtio mixed elements failed"; fi

# 20. virtio: @mentions code-quoted, bare #123 scoped, ## demoted.
python3 - "$D/vnotify.json" <<'EOF'
import json, sys
body = ("## What's Changed\n- netkvm fix by @alice in #1709\n"
        "See #42 and (see #43) for context.\n"
        "Contact ops@example.com, not @bob-smith.\n"
        "`@alreadycode` and `#99` stay literal.\n"
        "## Contributors\n")
json.dump({"tag_name": "mm322", "name": "b302", "html_url": "https://example.invalid/322",
           "body": body}, open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" virtio "$D/vnotify.json" 14000)"; then
  [[ "$out" == *'`@alice`'* && "$out" == *'`@bob-smith`'* ]] && ok "virtio mentions quoted" || bad "virtio mentions: $out"
  [[ "$out" == *'ops@example.com'* && "$out" != *'ops@`example`'* ]] && ok "virtio emails untouched" || bad "virtio email: $out"
  [[ "$out" == *"virtio-win/kvm-guest-drivers-windows#1709"* ]] && ok "virtio issues scoped" || bad "virtio scoping: $out"
  [[ "$out" != *$'\n#1709'* ]] && ok "virtio no bare autolinks" || bad "virtio bare # leak"
  [[ "$out" == *"### What's Changed"* ]] && ok "virtio headings demoted" || bad "virtio demote"
  [[ "$out" == *'`@alreadycode`'* ]] && ok "virtio code spans intact" || bad "virtio code span: $out"
else bad "virtio notify convert failed"; fi

# 21. wimlib explicit tarball with unreadable NEWS: no network fallback.
mkdir -p "$D/wtree/wimlib-9.9.9"
echo "no news here" > "$D/wtree/wimlib-9.9.9/README"
tar czf "$D/bad.tar.gz" -C "$D/wtree" wimlib-9.9.9 >/dev/null
if out="$(bash "$FETCH" wimlib 9.9.9 --tarball "$D/bad.tar.gz" 2>"$D/wexp.err")"; then
  grep -q "refusing network fallback" "$D/wexp.err" && ok "explicit tarball refuses fallback" || bad "explicit fallback warning: $(cat "$D/wexp.err")"
  grep -q "Upstream notes unavailable" <<<"$out" && ok "explicit tarball stub emitted" || bad "explicit stub: $out"
else bad "explicit bad tarball should still exit 0 (best-effort)"; fi

# 22. wimlib: non-UTF-8 NEWS.md decodes without traceback.
printf '## Version 1.14.5\n\n- caf\xe9 fix\n\n## Version 1.14.4\n' > "$D/latin.md"
if out="$(python3 "$CONVERT" wimlib "$D/latin.md" 1.14.5 14000 2>"$D/lat.err")"; then
  [[ "$out" == *"fix"* ]] && ok "wimlib latin-1 tolerated" || bad "wimlib latin: $out"
  [[ -s "$D/lat.err" ]] && bad "wimlib latin stderr: $(cat "$D/lat.err")" || ok "wimlib latin no traceback"
else bad "wimlib latin-1 crashed"; fi

# 23. virtio pagination path: pretty-printed multi-line page files merged.
mkdir -p "$D/pages"
python3 - "$D/pages/page-1.json" "$D/pages/page-2.json" <<'EOF'
import json, sys
p1 = [{"tag_name": "mm329", "name": "b305 <--> mm329",
       "html_url": "https://example.invalid/329",
       "body": "fixes regression from 0.1-302"} for _ in range(100)]
p2 = [{"tag_name": "mm322", "name": "b302 <--> mm322",
       "html_url": "https://example.invalid/322",
       "body": "## What's Changed\n- virtio win fix by @dev in #7"}]
json.dump(p1, open(sys.argv[1], "w"), indent=2)  # pretty multi-line
json.dump(p2, open(sys.argv[2], "w"), indent=2)
EOF
if out="$(VIRTIO_LISTING_FILE="$D/vlisting302.html" VIRTIO_PAGES_DIR="$D/pages" \
    bash "$FETCH" virtio --out "$D/vpaged.md" 2>"$D/vpaged.err")"; then
  grep -q "0.1.302" "$D/vpaged.md" && ok "virtio paged merge finds build" || bad "virtio paged: $(cat "$D/vpaged.md")"
  grep -q '`@dev`' "$D/vpaged.md" && ok "virtio paged mention quoted" || bad "virtio paged mention"
  grep -q "kvm-guest-drivers-windows#7" "$D/vpaged.md" && ok "virtio paged issue scoped" || bad "virtio paged issue"
else bad "fetch virtio pages-dir failed"; fi

# 24. qemu: comments stripped, multi-line templates, nested masks, H1 fence.
python3 - "$D/nest.json" <<'EOF'
import json, sys
wt = ("Intro. <!-- editorial note -->\n"
      "{{LongTemplate|a=1\n  indented body\n  }}\n"
      "  <nowiki># not a list</nowiki>\n"
      "```foo``` stays inline.\n"
      "# Top heading\n")
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/nest.json" 14000 https://example.invalid/cl)"; then
  printf '%s' "$out" > "$D/nest.out"
  python3 - "$D/nest.out" <<'EOF'
import sys
raw = open(sys.argv[1], "rb").read()
assert b"MASK" not in raw, "mask token leak"
assert b"\x00" not in raw, "NUL leak"
EOF
  [[ $? == 0 ]] && ok "qemu no mask/NUL leak" || bad "qemu mask leak"
  [[ "$out" != *"editorial"* ]] && ok "qemu comment stripped" || bad "qemu comment leak"
  [[ "$out" != *"LongTemplate"* ]] && ok "qemu multiline template stripped" || bad "qemu template leak: $out"
  [[ "$out" == *"1. Top heading"* ]] && ok "qemu # line is a list item" || bad "qemu heading: $out"
else bad "qemu nest convert failed"; fi
python3 - "$D/fence1.json" <<'EOF'
import json, sys
wt = "```foo```\n\n" + "x" * 500
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/fence1.json" 200 https://example.invalid/cl)"; then
  [[ "$out" == *'```foo```'* ]] && ok "qemu inline fence untouched" || bad "qemu fence false open: $out"
  [[ "${#out}" -le 200 ]] && ok "qemu fence cap holds" || bad "qemu fence cap: ${#out}"
else bad "qemu fence1 convert failed"; fi

# 25. virtio: H1 demoted, multi-backtick spans masked, token scoping.
if awk '/gh_curl "/{call=$0; if (getline nxt > 0) call=call nxt; if (call !~ /VIRTIO_API_BASE/) print call}' "$FETCH" | grep -q .; then
  bad "gh_curl used outside GitHub API"
else ok "token only sent to api.github.com"; fi
python3 - "$D/vmulti.json" <<'EOF'
import json, sys
body = ("# Big Title\n## Sub\n`` `@keep` span`` and `code @q` end.\n")
json.dump({"tag_name": "mm322", "name": "b302", "html_url": "https://example.invalid/322",
           "body": body}, open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" virtio "$D/vmulti.json" 14000)"; then
  [[ "$out" == *"## Big Title"* ]] && ok "virtio H1 demoted" || bad "virtio H1: $out"
  [[ "$out" == *"### Sub"* ]] && ok "virtio H3 stays nested" || bad "virtio sub: $out"
  [[ "$out" == *'`` `@keep` span``'* ]] && ok "virtio multi-backtick span intact" || bad "virtio keep: $out"
  [[ "$out" == *'`code @q`'* ]] && ok "virtio code span masks mention" || bad "virtio span: $out"
else bad "virtio multi convert failed"; fi

# 26. wimlib: Source cites basename; explicit failure warns exactly once.
mkdir -p "$D/sub"
tar czf "$D/sub/wimlib-1.14.5.tar.gz" -C "$D/tree" wimlib-1.14.5 >/dev/null
if out="$(bash "$FETCH" wimlib 1.14.5 --tarball "$D/sub/wimlib-1.14.5.tar.gz" 2>"$D/wbase.err")"; then
  grep -q "Source: wimlib-1.14.5.tar.gz" <<<"$out" && ok "wimlib basename cited" || bad "wimlib source: $out"
else bad "wimlib basename run failed"; fi
if out="$(bash "$FETCH" wimlib 9.9.9 --tarball "$D/bad.tar.gz" 2>"$D/wone.err")"; then
  [[ "$(grep -c '^warning:' "$D/wone.err")" == "1" ]] && ok "wimlib single warning" || bad "wimlib warnings: $(cat "$D/wone.err")"
else bad "explicit bad tarball should still exit 0 (best-effort)"; fi

# 27. qemu: whitespace-only lines, attribute tags, nowiki escaping, File captions.
python3 - "$D/hard.json" <<'EOF'
import json, sys
wt = ("Text.\n"
      "   \n"                       # whitespace-only: must not become a fence
      "  indented code();\n"
      "<pre class=\"x\">\nattr pre # not list\n</pre>\n"
      "<code style=\"y\">a < b</code>\n"
      "<nowiki># not heading</nowiki> and <nowiki><arch></nowiki>\n"
      "See [[File:a.png|thumb|[[Inner|x]] cap]] end.\n")
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/hard.json" 14000 https://example.invalid/cl)"; then
  printf '%s' "$out" > "$D/hard.out"
  n_fences="$(grep -c '^```' "$D/hard.out" || true)"
  # Two real fenced blocks (indented code + attr pre) -> exactly 4 fences.
  [[ "$n_fences" == "4" ]] && ok "qemu no empty fences ($n_fences)" || bad "qemu fence count $n_fences: $out"
  [[ "$out" == *"indented code();"* ]] && ok "qemu indented code kept" || bad "qemu indent: $out"
  [[ "$out" != *"1. attr pre"* ]] && ok "qemu attr pre masked" || bad "qemu attr pre: $out"
  [[ "$out" == *'`a < b`'* || "$out" == *'a &lt; b'* ]] && ok "qemu attr code kept" || bad "qemu attr code: $out"
  [[ "$out" == *'# not heading'* ]] && ok "qemu nowiki escaped" || bad "qemu nowiki: $out"
  [[ "$out" != *"<arch>"* ]] && ok "qemu nowiki html neutralized" || bad "qemu nowiki html: $out"
  [[ "$out" != *"File:"* && "$out" != *"thumb"* && "$out" != *"x cap"* ]] && ok "qemu File shells stripped" || bad "qemu file: $out"
else bad "qemu hard convert failed"; fi
python3 - "$D/hard2.json" <<'EOF'
import json, sys
wt = ("See [[File:a.png|thumb]] and [[File:b.png|400px]] and [[File:c.png|link=https://example.invalid]] end.\n"
      "Run {{code|1=-drive file=a.qcow2}} or <tt>tt --flag</tt> now.\n")
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/hard2.json" 14000 https://example.invalid/cl)"; then
  [[ "$out" != *"thumb"* && "$out" != *"400px"* && "$out" != *"link="* ]] && ok "qemu captionless File dropped" || bad "qemu options leak: $out"
  [[ "$out" == *'`-drive file=a.qcow2`'* ]] && ok "qemu code 1= stripped" || bad "qemu 1=: $out"
  [[ "$out" == *'`tt --flag`'* ]] && ok "qemu tt masked" || bad "qemu tt: $out"
else bad "qemu hard2 convert failed"; fi

# 28. virtio --no-scrape without --build: link-only stub, zero network.
# A poisoned API base plus a curl spy prove no outbound attempt is made.
mkdir -p "$D/nobin"
printf '#!/bin/sh\necho CURL-CALLED >> "$D/curl.log"\nexit 22\n' > "$D/nobin/curl"
chmod +x "$D/nobin/curl"
if out="$(PATH="$D/nobin:$PATH" VIRTIO_API_BASE="http://127.0.0.1:1" \
    bash "$FETCH" virtio --no-scrape --out "$D/noscrape.md" 2>/dev/null)"; then
  grep -q "Upstream notes unavailable" "$D/noscrape.md" && ok "virtio --no-scrape stub" || bad "virtio --no-scrape stub"
  grep -q "virtio-win/kvm-guest-drivers-windows/releases" "$D/noscrape.md" && ok "virtio --no-scrape link" || bad "virtio --no-scrape link"
  [[ -s "$D/curl.log" ]] && bad "virtio --no-scrape made network calls" || ok "virtio --no-scrape zero network"
else bad "virtio --no-scrape best-effort should exit 0"; fi
if bash "$FETCH" virtio --no-scrape --strict --out "$D/noscrape-s.md" >/dev/null 2>&1; then
  bad "virtio --no-scrape --strict should exit 1"
else [[ $? == 1 ]] && ok "virtio --no-scrape strict exits 1" || bad "virtio --no-scrape wrong exit $?"; fi

# 29. short inputs: unclosed fence closed without notice; noise-only rejected.
python3 - "$D/short.json" <<'EOF'
import json, sys
json.dump({"tag_name": "t", "name": "n", "html_url": "https://example.invalid/x",
           "body": "## Notes\n```\ncode with @a and #1\n"}, open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" virtio "$D/short.json" 14000)"; then
  [[ "$out" == *'```'*code* ]] && ok "virtio short fence closed" || bad "virtio short: $out"
  [[ "$out" != *"_Truncated"* ]] && ok "virtio short no notice" || bad "virtio short notice"
else bad "virtio short convert failed"; fi
python3 - "$D/noise.json" <<'EOF'
import json, sys
body = ("[![@a](https://avatars.githubusercontent.com/u/1?s=64)](https://example.invalid/a)\n"
        "3 people reacted\n")
json.dump({"tag_name": "t", "name": "n", "html_url": "https://example.invalid/x",
           "body": body}, open(sys.argv[1], "w"))
EOF
if python3 "$CONVERT" virtio "$D/noise.json" 14000 2>/dev/null; then
  bad "virtio noise-only should exit 3"
else [[ $? == 3 ]] && ok "virtio noise-only exits 3" || bad "virtio noise wrong exit $?"; fi
# Indented nowiki must not double-escape inside its fence.
python3 - "$D/dm.json" <<'EOF'
import json, sys
wt = "  <nowiki># not a list</nowiki>\n  <code>x = `y`</code>\n"
json.dump({"parse": {"title": "t", "pageid": 1, "wikitext": {"*": wt}}},
          open(sys.argv[1], "w"))
EOF
if out="$(python3 "$CONVERT" qemu "$D/dm.json" 14000 https://example.invalid/cl)"; then
  printf '%s' "$out" > "$D/dm.out"
  python3 - "$D/dm.out" <<'EOF'
import sys
raw = open(sys.argv[1], "rb").read()
assert b"\x00" not in raw and b"MASK" not in raw, "mask leak"
EOF
  [[ $? == 0 ]] && ok "qemu no mask/NUL leak" || bad "qemu mask leak"
  [[ "$out" == *"# not a list"* && "$out" != *'\# not a list'* ]] && ok "qemu fence raw, no escapes" || bad "qemu double-escape: $out"
else bad "qemu double-mask convert failed"; fi

# 30. --bare-out carries only the pure upstream note (no wrapper filler).
# wimlib converter: bare keeps the original version header, wrapped strips it.
if out="$(python3 "$CONVERT" wimlib "$D/news.md" 1.14.5 14000 bare)"; then
  [[ "$out" == *"## Version 1.14.5"* ]] && ok "wimlib bare keeps header" || bad "wimlib bare header: $out"
  [[ "$out" != *"_Truncated"* ]] && ok "wimlib bare no notice" || bad "wimlib bare notice"
else bad "wimlib bare convert failed"; fi
if python3 "$CONVERT" wimlib "$D/news.md" 1.14.5 14000 bogus 2>/dev/null; then
  bad "wimlib bogus 4th arg should fail"
else [[ $? == 2 ]] && ok "wimlib bogus arg exits 2" || bad "wimlib bogus wrong exit $?"; fi
# qemu converter: bare keeps upstream heading levels, drops the notice.
if out="$(python3 "$CONVERT" qemu "$D/small.json" 14000 https://example.invalid/cl bare)"; then
  [[ "$out" == *"# Top"* ]] && ok "qemu bare keeps levels" || bad "qemu bare levels: $out"
  [[ "$out" != *"## Top"* ]] && ok "qemu bare no demote" || bad "qemu bare demoted"
else bad "qemu bare convert failed"; fi
if out="$(python3 "$CONVERT" qemu "$D/big.json" 14000 https://example.invalid/cl bare)"; then
  [[ "${#out}" -le 14000 ]] && ok "qemu bare cap holds (${#out})" || bad "qemu bare cap: ${#out}"
  [[ "$out" != *"_Truncated"* ]] && ok "qemu bare no notice" || bad "qemu bare notice leak"
else bad "qemu bare truncation failed"; fi
if python3 "$CONVERT" qemu "$D/small.json" 14000 https://example.invalid/cl bogus 2>/dev/null; then
  bad "qemu bogus 4th arg should fail"
else [[ $? == 2 ]] && ok "qemu bogus arg exits 2" || bad "qemu bogus wrong exit $?"; fi
# virtio converter: bare keeps upstream heading levels, wrapped demotes.
if out="$(python3 "$CONVERT" virtio "$D/vnotify.json" 14000 bare)"; then
  [[ "$out" == *"## What's Changed"* ]] && ok "virtio bare keeps levels" || bad "virtio bare levels: $out"
  [[ "$out" != *"### What's Changed"* ]] && ok "virtio bare no demote" || bad "virtio bare demoted"
else bad "virtio bare convert failed"; fi
if python3 "$CONVERT" virtio "$D/vnotify.json" 14000 bogus 2>/dev/null; then
  bad "virtio bogus 3rd arg should fail"
else [[ $? == 2 ]] && ok "virtio bogus arg exits 2" || bad "virtio bogus wrong exit $?"; fi
# fetch CLI: --bare-out without a value exits 2.
if bash "$FETCH" wimlib 1.14.5 --bare-out 2>/dev/null; then bad "bare-out without value should fail"
else [[ $? == 2 ]] && ok "bare-out without value exits 2" || bad "bare-out wrong exit $?"; fi
if bash "$FETCH" virtio --bare-out 2>/dev/null; then bad "virtio bare-out without value should fail"
else [[ $? == 2 ]] && ok "virtio bare-out without value exits 2" || bad "virtio bare-out wrong exit $?"; fi
# fetch wimlib end-to-end: wrapped carries header+Source, bare is pure.
# (tarball built in test 8 above.)
if bash "$FETCH" wimlib 1.14.5 --tarball "$D/wimlib-1.14.5.tar.gz" \
    --out "$D/wrap.md" --bare-out "$D/bare.md" 2>/dev/null; then
  grep -q "## Upstream wimlib" "$D/wrap.md" && ok "wimlib wrapped header" || bad "wimlib wrapped header"
  grep -q "^Source:" "$D/wrap.md" && ok "wimlib wrapped source" || bad "wimlib wrapped source"
  grep -q "tarball fix" "$D/wrap.md" && ok "wimlib wrapped content (real path)" || bad "wimlib wrapped stubbed"
  grep -q "tarball fix" "$D/bare.md" && ok "wimlib bare content" || bad "wimlib bare content"
  grep -q "## Version 1.14.5" "$D/bare.md" && ok "wimlib bare header" || bad "wimlib bare header"
  grep -q "Upstream wimlib" "$D/bare.md" && bad "wimlib bare wrapper leak" || ok "wimlib bare no wrapper"
  grep -q "^Source:" "$D/bare.md" && bad "wimlib bare source leak" || ok "wimlib bare no source"
else bad "fetch wimlib bare failed"; fi
# fetch virtio end-to-end via fixture seams.
if VIRTIO_LISTING_FILE="$D/vlisting.html" VIRTIO_RELEASES_FILE="$D/vrel.json" \
    bash "$FETCH" virtio --out "$D/vwrap.md" --bare-out "$D/vbare.md" 2>/dev/null; then
  grep -q "## Upstream virtio-win" "$D/vwrap.md" && ok "virtio wrapped header" || bad "virtio wrapped header"
  grep -q "Stable virtio-win" "$D/vwrap.md" && ok "virtio wrapped stable" || bad "virtio wrapped stable"
  grep -q "netkvm: fix bug" "$D/vbare.md" && ok "virtio bare content" || bad "virtio bare content"
  grep -q "Upstream virtio-win" "$D/vbare.md" && bad "virtio bare wrapper leak" || ok "virtio bare no wrapper"
  grep -q "Stable virtio-win" "$D/vbare.md" && bad "virtio bare stable leak" || ok "virtio bare no stable"
  grep -q "^Source:" "$D/vbare.md" && bad "virtio bare source leak" || ok "virtio bare no source"
  grep -q "### What's Changed" "$D/vbare.md" && bad "virtio bare demoted" || ok "virtio bare levels kept"
else bad "fetch virtio bare failed"; fi
# fetch qemu end-to-end via the QEMU_JSON_FILE seam (no network).
python3 - "$D/q.json" <<'EOF'
import json, sys
json.dump({"parse": {"title": "ChangeLog/11.1", "pageid": 1,
           "wikitext": {"*": "= Top =\n# item one\n"}}},
          open(sys.argv[1], "w"))
EOF
if QEMU_JSON_FILE="$D/q.json" \
    bash "$FETCH" qemu 11.1 --out "$D/qwrap.md" --bare-out "$D/qbare.md" 2>/dev/null; then
  grep -q "## Upstream QEMU 11.1" "$D/qwrap.md" && ok "qemu wrapped header" || bad "qemu wrapped header"
  grep -q "^Source:" "$D/qwrap.md" && ok "qemu wrapped source" || bad "qemu wrapped source"
  grep -q "1. item one" "$D/qbare.md" && ok "qemu bare content" || bad "qemu bare content"
  grep -q "^# Top" "$D/qbare.md" && ok "qemu bare levels kept" || bad "qemu bare levels"
  grep -q "Upstream QEMU" "$D/qbare.md" && bad "qemu bare wrapper leak" || ok "qemu bare no wrapper"
  grep -q "^Source:" "$D/qbare.md" && bad "qemu bare source leak" || ok "qemu bare no source"
else bad "fetch qemu bare failed"; fi
# output validation happens before any work: a bad --out dir exits 2
# without writing --bare-out.
rm -f "$D/ord-bare.md"
if bash "$FETCH" wimlib 1.14.5 --tarball "$D/wimlib-1.14.5.tar.gz" \
    --out /nonexistent-dir-xyz/x.md --bare-out "$D/ord-bare.md" 2>/dev/null; then
  bad "bad --out dir should exit 2"
else
  [[ $? == 2 ]] && ok "bad --out dir exits 2" || bad "bad --out dir wrong exit $?"
  [[ ! -f "$D/ord-bare.md" ]] && ok "no bare file on --out validation failure" || bad "bare written before --out validated"
fi
# failure path: stub produces the wrapped fallback but no bare file.
rm -f "$D/vbare-none.md"
if VIRTIO_LISTING_FILE="$D/vlisting.html" VIRTIO_RELEASES_FILE="$D/vrel-nomatch.json" \
    bash "$FETCH" virtio --out "$D/vwrap-none.md" --bare-out "$D/vbare-none.md" 2>/dev/null; then
  grep -q "Upstream notes unavailable" "$D/vwrap-none.md" && ok "virtio stub wrapped" || bad "virtio stub wrapped"
  [[ ! -f "$D/vbare-none.md" ]] && ok "virtio stub writes no bare file" || bad "virtio stub bare leak"
else bad "virtio stub run should exit 0"; fi

PUB="$SCRIPT_DIR/publish-upstream-notes.sh"

# 31. publish helper: single copy path used by all three release jobs.
mkdir -p "$D/pub-up" "$D/pub-dist"
printf '# pure note\n' > "$D/pub-up/upstream-notes-bare.md"
if bash "$PUB" "$D/pub-up" "$D/pub-dist" 2>/dev/null; then
  [[ -f "$D/pub-dist/upstream-release-notes.md" ]] && ok "publish copies bare asset" || bad "publish copy missing"
  grep -q "# pure note" "$D/pub-dist/upstream-release-notes.md" && ok "publish content intact" || bad "publish content"
else bad "publish helper failed"; fi
mkdir -p "$D/pub-empty" "$D/pub-dist2" "$D/pub-zero"
if bash "$PUB" "$D/pub-empty" "$D/pub-dist2" 2>/dev/null; then
  [[ ! -f "$D/pub-dist2/upstream-release-notes.md" ]] && ok "publish skips missing bare" || bad "publish phantom file"
else bad "publish missing-bare should exit 0"; fi
: > "$D/pub-zero/upstream-notes-bare.md"
if bash "$PUB" "$D/pub-zero" "$D/pub-dist2" 2>/dev/null; then
  [[ ! -f "$D/pub-dist2/upstream-release-notes.md" ]] && ok "publish skips empty bare" || bad "publish empty asset"
else bad "publish empty-bare should exit 0"; fi
if bash "$PUB" 2>/dev/null; then bad "publish without args should fail"
else [[ $? == 2 ]] && ok "publish no args exits 2" || bad "publish no args wrong exit $?"; fi
if bash "$PUB" "$D/pub-up" "$D/no-such-dist" 2>/dev/null; then bad "publish missing dist should fail"
else [[ $? == 2 ]] && ok "publish missing dist exits 2" || bad "publish missing dist wrong exit $?"; fi

echo "---"
echo "pass=$pass fail=$fail"
[[ "$fail" == "0" ]]

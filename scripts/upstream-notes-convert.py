#!/usr/bin/env python3
"""Convert upstream changelogs to GitHub-Flavored-Markdown snippets.

Subcommands (all offline, file-based so payloads never transit via argv):
  qemu <wiki_json_file> <max_chars> <source_url>
  wimlib <news_file> <full_version> <max_chars> [bare]
  virtio-pick <listing_html_file> <releases_json_file> <item_out_file> [hint_build]
  virtio <release_json_file> <max_chars> [bare]

Prints the converted notes body to stdout. Appends a truncation notice only
when truncation actually occurred. Exits 3 when the expected content is not
found (caller maps this to a best-effort link-only snippet, or a hard error
under --strict). Exits 2 on bad CLI usage.

Bare mode (wimlib/virtio trailing "bare" arg) emits only the upstream
content: wimlib keeps the original "## Version X" header line, virtio keeps
upstream heading levels (no demotion), and neither appends a truncation
notice. For nesting under a wrapper H2, omit "bare" (default).
"""
import json
import re
import sys
from urllib.parse import urlparse

VIRTIO_REPO = "virtio-win/kvm-guest-drivers-windows"
VIRTIO_URL = "https://github.com/" + VIRTIO_REPO


def convert_wikitext(t, bare=False):
    # Scrub raw NULs so input can never collide with mask sentinel tokens.
    t = t.replace("\x00", "")
    # Mask spans where line-level rules must not apply: preformatted blocks
    # (whose '#'/'*' lines are code, not lists) and inline spans (whose
    # quotes/templates/links are literal). Fence wrappers are applied at
    # restore time so inserted ``` lines never pass through list processing.
    masks = []  # list of (kind, text)

    def stash(kind):
        def sub(m):
            masks.append((kind, (m.group(1) if m.lastindex else m.group(0))))
            return "\x00MASK%d\x00" % (len(masks) - 1)
        return sub

    # Order: block-level containers first (inner content untouched by later
    # passes), then comments, then templates, then leading-space lines, so
    # indented multi-line template bodies still close and strip cleanly.
    for pat in (r"<syntaxhighlight[^>]*>(.*?)</syntaxhighlight>",
                r"<pre(?:\s[^>]*)?>(.*?)</pre>"):
        t = re.sub(pat, stash("fence"), t, flags=re.S | re.I)
    t = re.sub(r"<nowiki(?:\s[^>]*)?>(.*?)</nowiki>", stash("raw"),
               t, flags=re.S | re.I)
    t = re.sub(r"<code(?:\s[^>]*)?>(.*?)</code>", stash("codespan"),
               t, flags=re.S | re.I)
    t = re.sub(r"<!--.*?-->", "", t, flags=re.S)

    # Magic words carry no release content.
    t = re.sub(r"__TOC__|__NOTOC__|__NOEDITSECTION__", "", t)

    # Links, innermost-outward: generic [[Page|label]]/[[Page]] links unwrap
    # to their display text, but File:/Image:/Category: tags are containers
    # whose inner links (e.g. captions) resolve first and whose shell is
    # stripped afterwards — so a nested [[File:...|...[[Link]]...]] leaves
    # no trailing caption fragments.
    def _inner_piped(m):
        target, label = m.group(1), m.group(2)
        if re.match(r"(?i)^(category|file|image):", target):
            return m.group(0)
        return label

    def _inner_plain(m):
        target = m.group(1)
        if re.match(r"(?i)^(category|file|image):", target):
            return m.group(0)
        return target

    for _ in range(10):
        nt = re.sub(r"\[\[([^[\]|]+)\|([^[\]|]+)\]\]", _inner_piped, t)
        nt = re.sub(r"\[\[([^[\]|]+)\]\]", _inner_plain, nt)
        if nt == t:
            break
        t = nt
    # Outer File/Image/Category shells (inner links already resolved, so no
    # bracket can remain inside). Embeds strip completely: captions are
    # optional in MediaWiki, so the last pipe segment is as often a layout
    # token (thumb, 400px, link=...) as prose — and a surviving caption
    # would point at a deleted image.
    for _ in range(5):
        nt = re.sub(r"\[\[(?:File|Image|Category):[^\[\]]*\]\]", "", t,
                    flags=re.I)
        if nt == t:
            break
        t = nt
    t = re.sub(r"\[\[([^|\]]+)\|([^\]]+)\]\]", r"\2", t)
    t = re.sub(r"\[\[([^\]]+)\]\]", r"\1", t)
    # External links: [https://url label] -> [label](url), bare [https://url].
    t = re.sub(r"\[(https?://[^\s\]]+)\s+([^\]]+)\]", r"[\2](\1)", t)
    t = re.sub(r"\[(https?://[^\s\]]+)\]", r"\1", t)

    # Inline code templates are masked, not inlined: their payloads must
    # survive list/heading/emphasis passes verbatim, inner backticks must
    # not break delimiter pairing, and MediaWiki's positional `1=` prefix
    # (required when the snippet contains `=`) must not leak. Unknown
    # templates are dropped (their args are transclusion parameters, not
    # prose). re.S so multi-line templates strip in one pass.
    def _stash_code(m):
        arg = re.sub(r"^1=", "", m.group(1))
        masks.append(("codespan", arg))
        return "\x00MASK%d\x00" % (len(masks) - 1)

    def _stash_tt(m):
        masks.append(("codespan", m.group(1)))
        return "\x00MASK%d\x00" % (len(masks) - 1)

    # Inline templates: keep the human-readable payload, drop the wrapper.
    # {{code|X}}/{{mono|X}}/{{var|X}}/{{samp|X}}/{{kbd|X}} -> `X`,
    # {{CVE|id}} -> CVE-id. Unknown templates are dropped (their args are
    # transclusion parameters, not prose). re.S so multi-line templates
    # (indented bodies, indented closing braces) strip in one pass.
    t = re.sub(r"\{\{(?:code|mono|var|samp|kbd|file)\|([^{}]*)\}\}",
               _stash_code, t, flags=re.S | re.I)
    t = re.sub(r"<tt(?:\s[^>]*)?>(.*?)</tt>", _stash_tt, t, flags=re.S | re.I)
    t = re.sub(r"\{\{CVE\|([^{}]*)\}\}", r"CVE-\1", t, flags=re.S | re.I)
    for _ in range(10):
        nt = re.sub(r"\{\{[^{}]*\}\}", "", t, flags=re.S)
        if nt == t:
            break
        t = nt
    # Consecutive leading-space lines are MediaWiki preformatted text, but
    # only when they carry visible content: whitespace-only blank lines
    # must not become empty fenced code blocks. Runs after template
    # stripping so swallowed braces can't corrupt it. Inner mask tokens
    # (e.g. an indented <nowiki>) resolve to their raw text first, so the
    # block never double-masks into escaped/entities-inside-fences output.
    def stash_fence_block(m):
        raw = re.sub(r"\x00MASK(\d+)\x00",
                     lambda mm: masks[int(mm.group(1))][1], m.group(1))
        masks.append(("fence", raw))
        return "\x00MASK%d\x00" % (len(masks) - 1)

    t = re.sub(r"((?:^[ \t]+[^\s\n].*(?:\n|$))+)", stash_fence_block, t,
               flags=re.M)

    # Lists BEFORE headings so '#' items never render as Markdown headers.
    # MediaWiki ordered (#/##) -> indented '1.', unordered (*/**) -> '-'.
    out = []
    for line in t.split("\n"):
        m = re.match(r"^(#+)(.*)$", line)
        if m:
            depth = len(m.group(1))
            out.append("  " * (depth - 1) + "1. " + m.group(2).strip())
            continue
        m = re.match(r"^(\*+)(.*)$", line)
        if m:
            depth = len(m.group(1))
            out.append("  " * (depth - 1) + "- " + m.group(2).strip())
            continue
        out.append(line)
    t = "\n".join(out)

    # Headings: = h1 = ... -> markdown '#'. Wrapped mode demotes one
    # level to nest beneath the wrapper's H2; bare mode keeps upstream
    # levels verbatim.
    def hd(m):
        level = len(m.group(1))
        if bare:
            return "#" * min(level, 6) + " " + m.group(2).strip()
        return "#" * min(level + 1, 6) + " " + m.group(2).strip()
    t = re.sub(r"^(=+)\s*(.*?)\s*\1\s*$", hd, t, flags=re.M)

    # Apostrophe markup is strictly single-line: never match across newlines,
    # longest delimiter first so '''''x''''' doesn't mangle. Literal ''
    # (e.g. file='') is left alone by requiring the body to start with a
    # non-space, non-quote character.
    t = re.sub(r"'''''([^'\s\n](?:[^'\n]*?[^'\s\n])?)'''''", r"***\1***", t)
    t = re.sub(r"'''([^'\s\n](?:[^'\n]*?[^'\s\n])?)'''", r"**\1**", t)
    t = re.sub(r"''([^'\s\n](?:[^'\n]*?[^'\s\n])?)''", r"*\1*", t)

    # Restore masked spans. Fence/code delimiters grow past any backtick run
    # inside the content so restored Markdown can't break. Loop boundedly so
    # nested placeholders always expand; scrub leftovers rather than leak.
    def backtick_fence(text):
        longest = 0
        for m in re.finditer(r"`+", text):
            longest = max(longest, len(m.group(0)))
        return "`" * max(3, longest + 1)

    def escape_nowiki(text):
        # Render nowiki content literally: neutralize HTML tags and every
        # Markdown metacharacter so `<nowiki># x</nowiki>` can't become a
        # heading and `<nowiki><arch></nowiki>` can't vanish as raw HTML.
        text = text.replace("&", "&amp;").replace("<", "&lt;")
        text = text.replace(">", "&gt;")
        return re.sub(r"([\\`*_{}\[\]()#+\-.!|~])", r"\\\1", text)

    def unmask(m):
        kind, text = masks[int(m.group(1))]
        text = text.strip("\n")
        if kind == "fence":
            fence = backtick_fence(text)
            return "\n%s\n%s\n%s\n" % (fence, text, fence)
        if kind == "codespan":
            run = 1
            for mm in re.finditer(r"`+", text):
                run = max(run, len(mm.group(0)) + 1)
            tick = "`" * run
            pad = " " if text.startswith("`") or text.endswith("`") else ""
            return "%s%s%s%s%s" % (tick, pad, text, pad, tick)
        if kind == "raw":
            return escape_nowiki(text)
        return text
    for _ in range(10):
        nt = re.sub("\x00MASK(\\d+)\x00", unmask, t)
        if nt == t:
            break
        t = nt
    t = re.sub(r"\x00MASK\d+\x00", "", t)
    return t.strip()


def scan_fence(text):
    """CommonMark §4.5 fence state: returns (char, length) of the still-open
    fence, or None. Backtick openers carry no info string containing
    backticks; closers are bare runs (trailing info text disqualifies)."""
    fence = None
    for line in text.split("\n"):
        if fence is None:
            m = re.match(r"^\s{0,3}(`{3,})([^`\n]*)$", line)
            if m:
                fence = ("`", len(m.group(1)))
                continue
            m = re.match(r"^\s{0,3}(~{3,})(.*)$", line)
            if m:
                fence = ("~", len(m.group(1)))
                continue
        else:
            m = re.match(r"^\s{0,3}(`{3,}|~{3,})[ \t]*$", line)
            if m and m.group(1)[0] == fence[0] \
                    and len(m.group(1)) >= fence[1]:
                fence = None
    return fence


def truncate_chars(t, max_chars, notice=""):
    """Cap output at max_chars Unicode chars (total, notice included).

    Backtracks to a line boundary, closes an unclosed fenced block using the
    exact opening fence, and never emits negative slices. Appends `notice`
    only when truncation occurred; the fence closer outranks the notice, so
    an open fence is always closed and the notice is never sliced mid-token.
    Returns (text, was_truncated).
    """
    if max_chars <= 0:
        return "", True
    truncated = len(t) > max_chars
    if not truncated and scan_fence(t) is None:
        return t, False
    TRAIL = 1  # print() trailing newline
    # Notice only when input was actually truncated; a lone open fence is
    # closed without any notice.
    use_notice = truncated
    room = max_chars - (len(notice) if use_notice else 0) - TRAIL
    if room < 1:
        use_notice = False
        room = max(0, max_chars - TRAIL)
    cut = t[:room]
    # Initial line backtrack runs once, and only when actually truncating:
    # a lone open fence must not shed content. Retry iterations below shed
    # strictly one line at a time, so fence-closing overhead never drops
    # extra lines.
    if truncated:
        nl = cut.rfind("\n")
        if nl > int(len(cut) * 0.8):
            cut = cut[:nl]
        cut = cut.rstrip()
    while True:
        fence = scan_fence(cut)
        close_str = ("\n" + fence[0] * fence[1]) if fence else ""
        total = len(cut) + len(close_str) + (len(notice) if use_notice else 0)
        if total <= max_chars - TRAIL or not cut:
            break
        # Over budget: shed the last line (re-evaluating fence state).
        nlnl = cut.rfind("\n")
        cut = cut[:nlnl].rstrip() if nlnl > 0 else ""
    out = cut + close_str + (notice if use_notice else "")
    return out, True


def cmd_qemu(json_path, max_chars, url, bare=False):
    try:
        with open(json_path, encoding="utf-8", errors="replace") as f:
            d = json.load(f)
        t = d["parse"]["wikitext"]["*"]
        if not isinstance(t, str):
            raise ValueError("wikitext is not a string")
    except (OSError, ValueError, KeyError) as e:
        print("error: cannot parse wiki JSON: %s" % e, file=sys.stderr)
        return 3
    if bare:
        # Pure upstream content only: no truncation-notice filler.
        body, _ = truncate_chars(convert_wikitext(t, bare=True), max_chars, "")
    else:
        notice = "\n\n_Truncated for length — full notes: %s_" % url
        body, _ = truncate_chars(convert_wikitext(t), max_chars, notice)
    print(body)
    return 0


def cmd_wimlib(news_path, ver, max_chars, bare=False):
    try:
        with open(news_path, encoding="utf-8", errors="replace") as f:
            news = f.read().replace("\r", "")
    except (OSError, ValueError) as e:
        print("error: cannot read NEWS.md: %s" % e, file=sys.stderr)
        return 3
    # Header may carry trailing notes, e.g. "## Version 1.14.5 (2026-01-30)".
    # The wrapper already emits its own H2, so return only the section body.
    # Bare mode keeps the original upstream header line instead.
    pat = re.compile(r"^## Version " + re.escape(ver) + r"(?=[\s(:]|$).*$",
                     re.M)
    m = pat.search(news)
    if not m:
        print("error: no '## Version %s' section" % ver, file=sys.stderr)
        return 3
    header = m.group(0).strip()
    after = news[m.end():]
    nxt = re.search(r"^## Version ", after, flags=re.M)
    body = (after[:nxt.start()] if nxt else after).strip()
    if not body:
        print("error: empty '## Version %s' section" % ver, file=sys.stderr)
        return 3
    if bare:
        # Pure upstream section only: no truncation notice filler.
        body, _ = truncate_chars(header + "\n\n" + body, max_chars, "")
    else:
        notice = "\n\n_Truncated for length — see the full NEWS.md in the source._"
        body, _ = truncate_chars(body, max_chars, notice)
    print(body)
    return 0


MENTION_RE = re.compile(r"(?<![A-Za-z0-9._`/-])@([A-Za-z0-9]"
                        r"(?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?)")
ISSUE_RE = re.compile(r"(^|[\s(])#(\d+)\b")

AVATAR_HOST = "avatars.githubusercontent.com"
# Any https? URL in the line whose parsed hostname exactly matches the
# avatar CDN. Hostname comparison (not substring) so
# https://evil.example/#avatars.githubusercontent.com never matches.
_URL_CANDIDATE_RE = re.compile(r"https?://[^\s)\]]+")


def _has_avatar_host(line):
    for m in _URL_CANDIDATE_RE.finditer(line):
        try:
            if urlparse(m.group(0)).hostname == AVATAR_HOST:
                return True
        except ValueError:
            continue
    return False


def cmd_virtio_pick(listing_path, releases_path, item_out, hint_build):
    """Find the stable virtio-win build and its matching GitHub release.

    Prints "<build>|<tag>|<html_url>" and writes the matched release-item
    JSON to item_out. Matching is word-bounded: pass 1 on release name/tag
    (bNNN), pass 2 on body text (0.1-NNN). Exits 3 on any mismatch, so a
    newer release merely mentioning an older build can never hijack the pick.
    """
    try:
        with open(listing_path, encoding="utf-8", errors="replace") as f:
            listing = f.read()
    except (OSError, ValueError) as e:
        print("error: cannot read listing: %s" % e, file=sys.stderr)
        return 3
    builds = re.findall(r"virtio-win-0\.1\.(\d+)\.iso", listing)
    if hint_build:
        if not re.fullmatch(r"\d+", hint_build):
            print("error: --build must be numeric, got %r" % hint_build,
                  file=sys.stderr)
            return 3
        if builds and hint_build not in builds:
            print("error: hinted build 0.1-%s not in stable listing"
                  % hint_build, file=sys.stderr)
            return 3
        build = hint_build
    elif not builds:
        print("error: no virtio-win-0.1.NNN.iso in stable listing",
              file=sys.stderr)
        return 3
    else:
        build = str(max(int(b) for b in builds))
    try:
        with open(releases_path, encoding="utf-8") as f:
            releases = json.load(f)
    except (OSError, ValueError) as e:
        print("error: cannot parse releases JSON: %s" % e, file=sys.stderr)
        return 3
    if isinstance(releases, dict):
        # A GitHub error payload (rate limit, not found) is not a release.
        print("error: releases payload is an object, not a list: %s"
              % str(releases.get("message", releases))[:160], file=sys.stderr)
        return 3
    if not isinstance(releases, list):
        print("error: releases payload is not a list", file=sys.stderr)
        return 3
    title_pat = re.compile(r"\bb0*%s\b" % re.escape(build.lstrip("0") or "0"))
    body_pat = re.compile(r"\b0\.1[.-]%s\b" % re.escape(build))

    def is_release(r):
        return (isinstance(r, dict) and isinstance(r.get("tag_name"), str)
                and isinstance(r.get("html_url"), str))

    candidates = [r for r in releases if is_release(r)]
    match = None
    for r in candidates:  # pass 1: release name or tag
        if title_pat.search(r.get("name") or "") \
                or title_pat.search(r.get("tag_name") or ""):
            match = r
            break
    if match is None:  # pass 2: body version string
        for r in candidates:
            if body_pat.search(r.get("body") or ""):
                match = r
                break
    if match is None:
        print("error: no %s release matches build b%s" % (VIRTIO_REPO, build),
              file=sys.stderr)
        return 3
    try:
        with open(item_out, "w", encoding="utf-8") as f:
            json.dump(match, f)
    except (OSError, ValueError) as e:
        print("error: cannot write item file: %s" % e, file=sys.stderr)
        return 3
    print("%s|%s|%s" % (build, match["tag_name"], match["html_url"]))
    return 0


def cmd_virtio(release_path, max_chars, bare=False):
    """Sanitize one matched GitHub release item into a notes snippet.

    External @mentions are code-quoted (publishing them raw would spam
    upstream developers with notifications), bare #123 refs are scoped to
    the upstream repo (else they autolink to unrelated local issues), and
    avatar/reaction noise is dropped. Wrapped mode demotes every ATX level
    by one to nest beneath the wrapper's H2; bare mode keeps upstream
    heading levels and appends no truncation notice.
    """
    try:
        with open(release_path, encoding="utf-8") as f:
            rel = json.load(f)
        if not isinstance(rel, dict):
            raise ValueError("release item is not an object")
        body = rel.get("body") or ""
        if not isinstance(body, str):
            raise ValueError("release body is not a string")
    except (OSError, ValueError) as e:
        print("error: cannot parse release JSON: %s" % e, file=sys.stderr)
        return 3
    if not body.strip():
        print("error: empty release body", file=sys.stderr)
        return 3
    body = body.replace("\r", "").replace("\x00", "")
    # Mask fenced regions with a line-by-line CommonMark §4.5 scanner
    # (backtick openers carry no info string; closers are bare runs with
    # length >= the opener), so single-line ```spans``` are never mistaken
    # for fence openers and longer closers still close.
    masks = []

    def mask_span(text):
        masks.append(text)
        return "\x00VIRT%d\x00" % (len(masks) - 1)

    def mask_re(m):
        return mask_span(m.group(0))

    lines = body.split("\n")
    out_lines = []
    i = 0
    while i < len(lines):
        m = re.match(r"^\s{0,3}(`{3,})([^`\n]*)$", lines[i])
        if m:
            fence, k = "`", len(m.group(1))
        else:
            m = re.match(r"^\s{0,3}(~{3,})(.*)$", lines[i])
            fence, k = ("~", len(m.group(1))) if m else (None, 0)
        if fence is None:
            out_lines.append(lines[i])
            i += 1
            continue
        j = i + 1
        while j < len(lines):
            c = re.match(r"^\s{0,3}(`{3,}|~{3,})[ \t]*$", lines[j])
            if c and c.group(1)[0] == fence and len(c.group(1)) >= k:
                break
            j += 1
        end = min(j + 1, len(lines))  # include the closer; EOF closes too
        out_lines.append(mask_span("\n".join(lines[i:end])))
        i = end
    text = "\n".join(out_lines)
    # Inline code with exact-run delimiters: the closer must be the same
    # run length, so multi-backtick spans enclosing single backticks mask
    # whole instead of pairing inner fragments.
    text = re.sub(r"(?<!`)(`+)(?!`)([^\n]+?)(?<!`)\1(?!`)", mask_re, text)
    lines = []
    for line in text.split("\n"):
        # Contributor avatar galleries and reaction tallies are noise here.
        # Exact-host match: a mere substring would also drop
        # https://evil.example/#avatars.githubusercontent.com.
        if _has_avatar_host(line):
            continue
        if re.match(r"^\d+ (person|people) reacted$", line.strip()):
            continue
        # Scoped refs: "#123" -> "owner/repo#123" (autolinks upstream).
        line = ISSUE_RE.sub(r"\1%s#\2" % VIRTIO_REPO, line)
        # Code-quote mentions so release publication notifies nobody.
        line = MENTION_RE.sub(r"`@\1`", line)
        # Wrapped mode nests beneath the wrapper's H2: demote every ATX
        # level by one. Bare mode keeps upstream levels verbatim.
        if not bare:
            line = re.sub(r"^(#{1,5})(\s)", r"#\1\2", line)
        lines.append(line)
    text = re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip()

    def unmask(m):
        return masks[int(m.group(1))]
    text = re.sub("\x00VIRT(\\d+)\x00", unmask, text)
    if not text.strip():
        print("error: release body has no substantive text after filtering",
              file=sys.stderr)
        return 3
    url = rel.get("html_url") or ""
    if bare:
        # Pure upstream content only: no truncation-notice filler.
        text, _ = truncate_chars(text, max_chars, "")
    else:
        notice = ("\n\n_Truncated for length — full notes: %s_" % url) if url else ""
        text, _ = truncate_chars(text, max_chars, notice)
    print(text)
    return 0


def main():
    if len(sys.argv) < 2:
        print(__doc__.strip().splitlines()[0], file=sys.stderr)
        return 2
    cmd = sys.argv[1]
    args = sys.argv[2:]
    if cmd == "qemu":
        if len(args) not in (3, 4):
            print("usage: qemu <wiki_json> <max_chars> <source_url> [bare]",
                  file=sys.stderr)
            return 2
        path, maxc, url = args[:3]
        if len(args) == 4 and args[3] != "bare":
            print("usage: qemu <wiki_json> <max_chars> <source_url> [bare]",
                  file=sys.stderr)
            return 2
        bare = len(args) == 4
    elif cmd == "wimlib":
        if len(args) not in (3, 4):
            print("usage: wimlib <news_file> <version> <max_chars> [bare]",
                  file=sys.stderr)
            return 2
        path, ver, maxc = args[:3]
        if len(args) == 4 and args[3] != "bare":
            print("usage: wimlib <news_file> <version> <max_chars> [bare]",
                  file=sys.stderr)
            return 2
        bare = len(args) == 4
    elif cmd == "virtio-pick":
        if len(args) not in (3, 4):
            print("usage: virtio-pick <listing> <releases_json>"
                  " <item_out> [hint]", file=sys.stderr)
            return 2
        listing, releases, item_out = args[:3]
        hint = args[3] if len(args) == 4 else ""
    elif cmd == "virtio":
        if len(args) not in (2, 3):
            print("usage: virtio <release_json> <max_chars> [bare]", file=sys.stderr)
            return 2
        path, maxc = args[:2]
        if len(args) == 3 and args[2] != "bare":
            print("usage: virtio <release_json> <max_chars> [bare]", file=sys.stderr)
            return 2
        bare = len(args) == 3
    else:
        print("unknown subcommand (want qemu|wimlib|virtio-pick|virtio)",
              file=sys.stderr)
        return 2
    if cmd in ("qemu", "wimlib", "virtio"):
        try:
            maxc = int(maxc)
        except (ValueError, TypeError):
            print("usage error: max_chars must be an integer", file=sys.stderr)
            return 2
    if cmd == "qemu":
        return cmd_qemu(path, maxc, url, bare)
    if cmd == "wimlib":
        return cmd_wimlib(path, ver, maxc, bare)
    if cmd == "virtio-pick":
        return cmd_virtio_pick(listing, releases, item_out, hint)
    return cmd_virtio(path, maxc, bare)


if __name__ == "__main__":
    sys.exit(main())

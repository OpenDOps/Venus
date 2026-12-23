#!/usr/bin/env python3
"""merge-review.py — write a review in chunks, then merge and verify.

A review of 500–800 lines written in one Write call can exceed the per-request
API timeout (~180 s) — the hazard subagent-watch.md §1 guards subagents
against, and the parent is not exempt. So Step 6 (report.md §1a) writes the
review as `review-part<N><letter>.md` files in the work directory, one per
template block in order, and this script merges them into the review file,
removes the parts, and verifies every internal and cross-file markdown anchor.

Usage:
  merge-review.py <workdir> --out <review-file> [--keep-parts] [--max-lines 250]
  merge-review.py --check <review-file>

Merge mode: parts are matched as review-part<N><letter>.md inside <workdir>
and sorted naturally (part1, part2, part2a, part2b, part3 …), so an Issues
block that outgrows one chunk can be split at a section boundary without
renumbering. A part longer than --max-lines draws a warning (it was a large
single write), not an error. Parts are deleted after a successful merge
unless --keep-parts is given; an interrupted merge leaves them in place.

Check mode: verifies that every `](#anchor)` resolves to a heading in the file
and every `](other.md#anchor)` resolves in that file, using GitHub's slug
rules (lowercase; everything but letters, digits, spaces, hyphens and
underscores removed; spaces to hyphens; a repeated heading gets -1, -2 …).
Exit codes: 0 ok, 1 broken anchors, 2 no parts found / nothing to merge.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

PART_RE = re.compile(r"^review-part(\d+)([a-z]?)\.md$")
ATX_RE = re.compile(r"^#{1,6}\s+(.+?)\s*#*\s*$")
LINK_RE = re.compile(r"\]\(([^)\s]+)\)")
HTML_ID_RE = re.compile(r"<a\s+(?:id|name)=[\"']([^\"']+)[\"']", re.I)


def strip_markup(text: str) -> str:
    """Reduce a heading to the plain text GitHub renders before slugging."""
    text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", text)  # [text](url) -> text
    text = re.sub(r"<[^>]+>", "", text)  # html tags
    # Underscores are emphasis only around a word (`_word_`), never inside one and never in a
    # code span: `rebuild_waiting` keeps its underscore in GitHub's slug.
    parts = re.split(r"(`[^`]*`)", text)
    parts = [p if p.startswith("`") else re.sub(r"(?<!\w)_([^_]+)_(?!\w)", r"\1", p) for p in parts]
    text = re.sub(r"[*`~]", "", "".join(parts))  # emphasis / code fences
    return text.strip()


def slugify(heading: str) -> str:
    h = strip_markup(heading).lower()
    h = re.sub(r"[^\w\s-]", "", h)
    return re.sub(r"\s", "-", h)  # one hyphen per space: "a = b" slugs to "a--b"


def headings_of(path: Path) -> set[str]:
    slugs: set[str] = set()
    seen: dict[str, int] = {}
    in_fence = False
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.lstrip().startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        slugs.update(HTML_ID_RE.findall(line))  # explicit anchors: <a id="rf1">
        m = ATX_RE.match(line)
        if not m:
            continue
        base = slugify(m.group(1))
        n = seen.get(base, 0)
        seen[base] = n + 1
        slugs.add(base if n == 0 else f"{base}-{n}")
    return slugs


def broken_anchors(review: Path) -> list[str]:
    own = headings_of(review)
    others: dict[Path, set[str]] = {}
    bad: list[str] = []
    for target in LINK_RE.findall(review.read_text(encoding="utf-8", errors="replace")):
        if re.match(r"^[a-z][a-z0-9+.-]*:", target) or target.startswith("//"):
            continue  # http:, https:, mailto:, …
        path_part, _, frag = target.partition("#")
        if not frag:
            continue  # a plain file link — existence is not this check's job
        if path_part == "":
            if frag not in own:
                bad.append(f"#{frag}")
            continue
        other = (review.parent / path_part).resolve()
        if other.suffix != ".md" or not other.is_file():
            continue  # cross-file anchors are checked for .md files that exist
        if other not in others:
            others[other] = headings_of(other)
        if frag not in others[other]:
            bad.append(target)
    return sorted(set(bad))


def natural_parts(workdir: Path) -> list[Path]:
    parts = []
    for p in workdir.iterdir():
        m = PART_RE.match(p.name)
        if m and p.is_file():
            parts.append((int(m.group(1)), m.group(2), p))
    return [p for _, _, p in sorted(parts, key=lambda t: (t[0], t[1]))]


def merge(workdir: Path, out: Path, keep_parts: bool, max_lines: int) -> int:
    parts = natural_parts(workdir)
    if not parts:
        print(f"merge-review: no review-part*.md in {workdir}", file=sys.stderr)
        return 2
    chunks = []
    for p in parts:
        body = p.read_text(encoding="utf-8").rstrip("\n") + "\n"
        n = body.count("\n")
        if n > max_lines:
            print(f"merge-review: warning: {p.name} is {n} lines (> {max_lines}); "
                  "next time cut it at a section boundary", file=sys.stderr)
        chunks.append(body)
        print(f"merge-review: part {p.name} ({n} lines)")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(chunks), encoding="utf-8")
    print(f"merge-review: wrote {out} ({out.read_text(encoding='utf-8').count(chr(10))} lines, "
          f"{len(parts)} parts)")
    bad = broken_anchors(out)
    if bad:
        for b in bad:
            print(f"merge-review: BROKEN anchor {b}", file=sys.stderr)
        print("merge-review: parts kept so the cut can be fixed and the merge re-run",
              file=sys.stderr)
        return 1
    print("merge-review: all anchors resolve")
    if not keep_parts:
        for p in parts:
            p.unlink()
        print(f"merge-review: removed {len(parts)} part(s)")
    return 0


def check(review: Path) -> int:
    bad = broken_anchors(review)
    links = len(LINK_RE.findall(review.read_text(encoding="utf-8", errors="replace")))
    heads = len(headings_of(review))
    if bad:
        for b in bad:
            print(f"merge-review: BROKEN anchor {b}", file=sys.stderr)
        print(f"merge-review: {len(bad)} broken of {links} links ({heads} headings)",
              file=sys.stderr)
        return 1
    print(f"merge-review: {review}: all {links} links resolve against {heads} headings")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("workdir", nargs="?", help="work directory holding review-part*.md (merge mode)")
    ap.add_argument("--out", help="review file to write (merge mode)")
    ap.add_argument("--check", metavar="REVIEW", help="verify anchors of an existing review file")
    ap.add_argument("--keep-parts", action="store_true", help="do not delete the parts after merging")
    ap.add_argument("--max-lines", type=int, default=250, help="warn above this many lines per part")
    args = ap.parse_args()
    if args.check:
        return check(Path(args.check))
    if not args.workdir or not args.out:
        ap.error("merge mode needs <workdir> and --out <review-file>")
    return merge(Path(args.workdir), Path(args.out), args.keep_parts, args.max_lines)


if __name__ == "__main__":
    sys.exit(main())

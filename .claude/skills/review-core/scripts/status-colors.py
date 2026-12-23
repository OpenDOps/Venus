#!/usr/bin/env python3
"""status-colors.py: the status markers of a review file.

Every status of a review written from the shared template carries a color marker, so that the
Decisions table, the Issues table and each issue read at a glance:

    🟢  finished      an issue `Done`, `Accepted` or `Overstated`; a decision `Taken` (any form) or `Closed`;
                      a spec change `Approved`, `Approved (auto)`, `Rejected` or `Applied`
    🟡  in hand, or waiting on a choice
                      an issue `In progress`, `Testing`, `Paused` or `Blocked`;
                      a decision `Open` or `Taken in part`; a spec change `Open`
    🔴  to do         an issue `Open`

A spec change is an `SD` row: in the ledger `06-spec-changes.md`, in the approval table of a
specification report, or under an `### SDn.` heading. Its status is the cell that says the word.

    status-colors.py <review-file>            add or correct the markers, in place
    status-colors.py <review-file> --check    change nothing; exit 1 and list what is missing or wrong
    status-colors.py <review-file> --legend   print the legend as markdown

Where the markers go: the last cell of every row of the Decisions table and of the Issues table,
the `**Status:**` line of every issue, and the dated markers of the Fix order (`**Done on …**`,
`**Overstated on …**`, `**In progress** since …`, `**Testing** since …`, `**Paused** since …`, `**Blocked …**`). A status is the first word
after the marker: readers match the word, never the marker, so a file written without markers
reads the same. Needs python3 (3.6 or newer) and nothing else.
"""

import re
import sys

GREEN, YELLOW, RED = "\U0001F7E2", "\U0001F7E1", "\U0001F534"
MARKERS = (GREEN, YELLOW, RED)

DECISION_RULES = [
    (("open", "taken in part"), YELLOW),
    (("taken", "closed", "decided"), GREEN),
]
CHANGE_RULES = [  # a spec change (SD row of 06-spec-changes.md, or the approval table of a specification report)
    (("open",), YELLOW),
    (("approved", "rejected", "applied"), GREEN),
]
ISSUE_RULES = [
    (("done", "accepted", "overstated"), GREEN),
    (("in progress", "testing", "paused", "blocked"), YELLOW),
    (("open",), RED),
]
FIX_ORDER_RULES = [  # (bold marker prefix, color)
    ("done", GREEN),
    ("overstated", GREEN),
    ("in progress", YELLOW),
    ("testing", YELLOW),
    ("paused", YELLOW),
    ("blocked", YELLOW),
]

LEGEND = """**Status colors.** Every status in this file carries a marker: 🟢 finished — an issue `Done`, `Accepted` or `Overstated`, a decision `Taken` or `Closed`; 🟡 in hand or waiting on a choice — an issue `In progress`, `Testing`, `Paused` or `Blocked`, a decision `Open` or `Taken in part`; 🔴 to do — an issue `Open`. The review skills write the markers when the review is assembled; `implement-fixes`, `spec-sync` and anyone who takes a decision by hand keep them current (`status-colors.py <review-file>` corrects them all; `--check` verifies)."""


def color_for(cell, rules):
    """The marker for a status cell, or None when its first word is not a status."""
    text = cell.strip()
    for m in MARKERS:
        if text.startswith(m):
            text = text[len(m):].strip()
    low = " ".join(text.split()).lower().strip("*`")
    if not low:
        return None
    for words, color in rules:
        for w in words:
            if low == w or low[len(w):len(w) + 1] in (" ", ":", ".", ",", ";", "*", "(", ")"):
                if low.startswith(w):
                    return color
    return None


def set_marker(cell, color):
    text = cell.strip()
    for m in MARKERS:
        if text.startswith(m):
            text = text[len(m):].lstrip()
            break
    return " %s %s " % (color, text)


def split_row(line):
    """'| a | b | c |' -> [' a ', ' b ', ' c '], or None when the line is not a table row."""
    s = line.strip()
    if not s.startswith("|") or not s.endswith("|"):
        return None
    return [c for c in re.split(r"(?<!\\)\|", s)[1:-1]]


def section_of(lines, i):
    """The heading text of the section line i belongs to ('' before the first heading)."""
    for k in range(i, -1, -1):
        if lines[k].startswith("#"):
            return lines[k].lstrip("#").strip()
    return ""


def process(text):
    lines = text.split("\n")
    changes = []  # (line number, what, before, after)
    section = ""
    in_fix_order = False
    for i, line in enumerate(lines):
        if line.startswith("#"):
            section = line.lstrip("#").strip()
            in_fix_order = section.lower().startswith("fix order")
            continue
        # 1. The summary tables: Decisions and Issues (status in the last cell), and a spec-change
        #    table (an SD row: the ledger 06-spec-changes.md, or a report's approval table) where the
        #    status is the cell that says Open / Approved / Rejected / Applied — the ledger has more
        #    columns after it.
        cells = split_row(line)
        if cells and len(cells) >= 2 and (re.match(r"^\s*\[[A-Z]+\d+\]\(", cells[0]) or re.match(r"^\s*SD\d+\s*$", cells[0])):
            is_change = bool(re.match(r"^\s*\[?SD\d+", cells[0]))
            is_decision = not is_change and "decisions" in section.lower()
            is_issue = not is_change and section.lower().startswith("issues")
            if not (is_decision or is_issue or is_change):
                continue
            if is_change:
                idx = next((k for k, c in enumerate(cells)
                            if re.match(r"^(open|approved|rejected|applied)\b", re.sub(r"^[^\w]+", "", c.strip().lower()))), None)
                if idx is None:
                    changes.append((i + 1, "unknown status", line, None))
                    continue
            else:
                idx = len(cells) - 1
            color = color_for(cells[idx], CHANGE_RULES if is_change else DECISION_RULES if is_decision else ISSUE_RULES)
            if color is None:
                if cells[idx].strip() and cells[idx].strip() != "Status":
                    changes.append((i + 1, "unknown status", line, None))
                continue
            new_cell = set_marker(cells[idx], color)
            if new_cell != cells[idx]:
                cells[idx] = new_cell
                changes.append((i + 1, "table", line, "|" + "|".join(cells) + "|"))
                lines[i] = "|" + "|".join(cells) + "|"
            continue
        # 2. The status of an issue, inside its `**Severity:** … **Status:** <word> …` line,
        #    or of a decision when the line sits under a `### Dn.` heading (a decision reads
        #    `Taken` / `Open`, which only the decision rules know).
        if "**Status:**" in line:
            head, _, rest = line.partition("**Status:**")
            rules = CHANGE_RULES if re.match(r"^SD\d+\.", section) else \
                DECISION_RULES if re.match(r"^D\d+\.", section) else ISSUE_RULES
            color = color_for(rest, rules)
            if color is None:
                if rest.strip():
                    changes.append((i + 1, "unknown status", line, None))
                continue
            body = rest.lstrip()
            for c in MARKERS:
                if body.startswith(c):
                    body = body[len(c):].lstrip()
                    break
            new_line = head + "**Status:** " + color + " " + body
            if new_line != line:
                changes.append((i + 1, "status line", line, new_line))
                lines[i] = new_line
            continue
        # 3. The dated markers of the Fix order.
        if in_fix_order:
            new_line = mark_fix_order(line)
            if new_line != line:
                changes.append((i + 1, "fix order", line, new_line))
                lines[i] = new_line
    return "\n".join(lines), changes


def mark_fix_order(line):
    """Put the right marker in front of the first dated bold marker of a Fix order item."""
    for prefix, color in FIX_ORDER_RULES:
        for m in re.finditer(r"\*\*(%s)" % prefix, line, re.I):
            if line[:m.start()].count("`") % 2 == 1:
                continue  # inside inline code: an example, not a marker
            break
        else:
            continue
        before = line[:m.start()]
        bare = before.rstrip()
        for c in MARKERS:
            if bare.endswith(c):
                if c == color:
                    return line
                return bare[:-len(c)].rstrip() + " " + color + " " + line[m.start():]
        return before + ("" if before.endswith(" ") else " ") + color + " " + line[m.start():]
    return line


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    flags = [a for a in args if a.startswith("--")]
    paths = [a for a in args if not a.startswith("--")]
    if "--legend" in flags:
        print(LEGEND)
        return 0
    if len(paths) != 1 or any(f not in ("--check",) for f in flags):
        print(__doc__, file=sys.stderr)
        return 2
    path = paths[0]
    with open(path, "r", encoding="utf-8") as f:
        text = f.read()
    new_text, changes = process(text)
    fixed = [c for c in changes if c[3] is not None]
    unknown = [c for c in changes if c[3] is None]
    if "--check" in flags:
        for n, kind, before, _ in fixed:
            print("%s:%d: %s lacks or misplaces its marker: %s" % (path, n, kind, before[:90]))
        for n, kind, before, _ in unknown:
            print("%s:%d: %s is not a status this script knows: %s" % (path, n, kind, before[:90]))
        if fixed or unknown:
            return 1
        print("%s: every status carries its marker" % path)
        return 0
    with open(path, "w", encoding="utf-8") as f:
        f.write(new_text)
    print("%s: %d marker(s) written" % (path, len(fixed)))
    for n, kind, before, _ in unknown:
        print("%s:%d: not a known status, left as it is: %s" % (path, n, before[:90]))
    return 0


if __name__ == "__main__":
    sys.exit(main())

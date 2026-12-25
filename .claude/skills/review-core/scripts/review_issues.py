#!/usr/bin/env python3
"""review_issues.py: read the issues of a review file, and check that each status fits its issue.

    review_issues.py <review-file> [--open-only]
        exit 0 when every issue passes, 1 with one line per problem.

What it checks (report.md §3, "An Open issue asks for a change"):

    - an Open issue has a Fix that changes something;
    - a reuse issue (Kind `Reuse`) carries a complete **Barrier.** line, and its status is the one
      that line leads to. --open-only checks the Open issues alone (pr-comments.py uses it).

The Barrier line:

    **Barrier.** Copies differ: no. Keeps them apart: `checkLimit` is unexported, import allowed;
    source `api/limit.go::checkLimit`. Drift caught: yes, `TestA` (our copy, mutation),
    `TestB` (both copies).

    Copies differ       yes | no. `yes, accepted by <document anchor>` when the design records it.
    Keeps them apart    none | what does it, then `source` and the place in backticks that shows it.
    Drift caught        yes, with the tests in backticks | no | blocked (<why>).

    differ   apart     caught          status
    yes      any       any             Open; Accepted only with `accepted by <anchor>`
    no       none      any             Open: share the code
    no       a source  yes             Accepted
    no       a source  no / blocked    Open: add the missing test

Also imported by pr-comments.py and issue-closure.py: the review has one parser. Needs python3 (3.7+).
"""

import re
import sys

SEVERITIES = ("Critical", "High", "Medium", "Low")
FINISHED = ("Done", "Accepted", "Overstated")
STATUS_CELL = re.compile(
    r"(?:🔴|🟡|🟢)\s+(Open|Accepted|Overstated|Done|In progress|Testing|Paused|Blocked)\b"
)
TABLE_HEAD = "| # | Severity | Issue |"
HEADING = re.compile(r"^## ([A-Z]+\d+)\. (.+)$")
ROW_ID = re.compile(r"^\[?([A-Z]+\d+)\b")
FIELD = re.compile(r"^\*\*[A-Z][^*]{0,40}?[.:]\*\*")
NO_CHANGE = re.compile(r"^(?:none|nothing|no (?:code |production )?changes?)\b", re.I)
BARRIER = re.compile(
    r"Copies differ:\s*(?P<differ>yes|no)\b(?P<differ_note>.*?)"
    r"Keeps them apart:\s*(?P<apart>.+?)\s*"
    r"Drift caught:\s*(?P<caught>yes|no|blocked)\b(?P<caught_note>.*)$",
    re.S | re.I,
)


class ReviewError(Exception):
    pass


def split_row(line):
    return [cell.strip() for cell in re.split(r"(?<!\\)\|", line.strip().strip("|"))]


def sections(lines):
    """{issue id: [lines of its section]}"""
    found, current = {}, None
    for line in lines:
        match = HEADING.match(line)
        if match:
            current = match.group(1)
            found[current] = []
        elif line.startswith("## "):
            current = None
        elif current:
            found[current].append(line)
    return found


def field(section, name):
    """The text of one `**Name.**` field: from its label to the next field, rule or section end."""
    label = re.compile(r"^\*\*%s[.:]\*\*\s*" % re.escape(name))
    out, inside = [], False
    for line in section:
        if not inside:
            match = label.match(line)
            if match:
                inside = True
                out.append(line[match.end():])
            continue
        if FIELD.match(line) or line.strip() == "---":
            break
        out.append(line)
    return "\n".join(out).strip()


def parse(path):
    """The issues in table order, each with its section."""
    with open(path, encoding="utf-8") as handle:
        lines = handle.read().splitlines()
    bodies = sections(lines)
    issues, in_table = [], False
    for line in lines:
        if line.startswith(TABLE_HEAD):
            in_table = True
            continue
        if not in_table:
            continue
        if not line.startswith("|"):
            break
        if line.startswith("| ---"):
            continue
        cols = split_row(line)
        status = STATUS_CELL.search(cols[6]) if len(cols) >= 7 else None
        ident = ROW_ID.match(cols[0])
        if not status or not ident or cols[1] not in SEVERITIES:
            raise ReviewError("cannot parse issue row: %s" % line)
        section = bodies.get(ident.group(1), [])
        text = "\n".join(section)
        kind = re.search(r"\*\*Test:\*\*\s*kind\s*`(\w+)`", text)
        issues.append({
            "id": ident.group(1),
            "severity": cols[1],
            "title": cols[2],
            "reuse": bool(re.search(r"\bReuse\b", cols[3])),
            "coverage": bool(re.search(r"\bCoverage\b", cols[3])),
            "kind": cols[3],
            "decisions": re.findall(r"\[(S?D\d+)\b", cols[5]),
            "status": status.group(1),
            "status_text": cols[6] + "\n" + "\n".join(l for l in section if "**Status:**" in l),
            "oracle_kind": kind.group(1) if kind else None,
            "where": field(section, "Where"),
            "fix": field(section, "Fix"),
            "barrier": field(section, "Barrier"),
            "text": text,
        })
    if not issues:
        raise ReviewError("no issues table in %s" % path)
    return issues


def expected_reuse_status(line):
    """(status, reason, problem) of a Barrier line; problem is set when the line is incomplete."""
    if not line:
        return None, None, "has no **Barrier.** line"
    match = BARRIER.search(line)
    if not match:
        return None, None, "Barrier line needs `Copies differ:`, `Keeps them apart:` and `Drift caught:`, in that order"
    if match.group("differ").lower() == "yes":
        if re.search(r"accepted by\s+\S", match.group("differ_note")):
            return "Accepted", "the design records the difference", None
        return "Open", "the copies differ, which is a defect", None
    apart = match.group("apart").strip()
    if re.match(r"none\b", apart, re.I):
        return "Open", "nothing keeps the copies apart, so the code can be shared", None
    if not re.search(r"\bsource\b[^`]*`[^`]+`", apart):
        return None, None, "names a barrier with no `source` place that shows it"
    caught = match.group("caught").lower()
    if caught == "yes":
        if not re.search(r"`[^`]+`", match.group("caught_note")):
            return None, None, "says drift is caught but names no test"
        return "Accepted", "the copy is justified and drift is caught", None
    return "Open", "the copy is justified but drift is not caught, so the fix is the missing test", None


def first_step(fix):
    for line in fix.splitlines():
        line = re.sub(r"^\s*(?:\d+\.|-)\s*", "", line).strip()
        if line:
            return line
    return ""


def problems(issues, open_only=False):
    found = []
    for issue in issues:
        status, name = issue["status"], "%s (%s)" % (issue["id"], issue["title"])
        if status in ("Done", "Overstated") or (open_only and status != "Open"):
            continue
        if status == "Open" and NO_CHANGE.match(first_step(issue["fix"])):
            found.append("%s is Open but its Fix asks for no change: it is Accepted or Overstated" % name)
        if not issue["reuse"]:
            continue
        wanted, reason, problem = expected_reuse_status(issue["barrier"])
        if problem:
            found.append("%s %s" % (name, problem))
        elif wanted == "Accepted" and status != "Accepted":
            found.append("%s is %s but must be Accepted: %s" % (name, status, reason))
        elif wanted == "Open" and status == "Accepted":
            found.append("%s is Accepted but must be Open: %s" % (name, reason))
    return found


def main(argv):
    args = [arg for arg in argv if arg != "--open-only"]
    if len(args) != 1 or args[0].startswith("-"):
        sys.stderr.write("usage: review_issues.py <review-file> [--open-only]\n")
        return 2
    try:
        found = problems(parse(args[0]), "--open-only" in argv)
    except (OSError, ReviewError) as exc:
        sys.stderr.write("review_issues: %s\n" % exc)
        return 2
    for line in found:
        print(line)
    print("issues: %s" % ("%d problem(s)" % len(found) if found else "ok"))
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

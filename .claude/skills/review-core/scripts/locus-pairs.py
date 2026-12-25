#!/usr/bin/env python3
"""locus-pairs.py: a shared helper does not hide the later classify pair.

    locus-pairs.py <workdir> check
        exit 0 when every later pair after a shared helper is on the multi-locus
        rule list; exit 1 with one line per problem.

The rule is design-code-review-v2 Step 2, Rule locality.

02-context.md must carry:

    ## Locus inventory
    A Rule-implementation row's kind cell names `delegates → <helper>` or
    `independent`, and `then <symbol>` when the body calls a helper and then
    another function.

    ## Multi-locus rules
    Two callers that share a helper and then classify, compare, or rewrite on
    their own appear together on one row. A row that only tags those callers as
    `delegates → <helper>` does not close the later pair.

Needs python3 (3.7+).
"""

import os
import re
import sys

DELEGATES = re.compile(r"delegates\s*→\s*`?([A-Za-z0-9_./:-]+)`?", re.I)
THEN = re.compile(r"\bthen\s+`?([A-Za-z0-9_./:-]+)`?", re.I)
INDEPENDENT = re.compile(r"\bindependent\b", re.I)
RULEISH = re.compile(
    r"\b(rule|classifier|unwrap|delegates|independent|classify|predicate|bound)\b",
    re.I,
)
FUNC = re.compile(r"`([^`]+)`")


def die(message, code=1):
    sys.stderr.write("locus-pairs: %s\n" % message)
    sys.exit(code)


def cells(line):
    return [cell.strip() for cell in re.split(r"(?<!\\)\|", line.strip().strip("|"))]


def section(lines, title):
    out, inside = [], False
    for line in lines:
        if line.startswith("## "):
            if inside:
                break
            inside = line.strip() == title
            continue
        if inside:
            out.append(line)
    return out


def table_rows(lines):
    rows = []
    for line in lines:
        if not line.startswith("|"):
            continue
        parts = cells(line)
        if not parts or parts[0].startswith("---"):
            continue
        header = parts[0].lower()
        if header in ("locus", "id", "rule", "rule / boundary"):
            continue
        rows.append(parts)
    return rows


def locus_name(cell):
    found = FUNC.findall(cell)
    if found:
        return found[0]
    return cell.strip().strip("`")


def short_name(locus):
    if "::" in locus:
        return locus.split("::")[-1]
    return locus


def names_in(text):
    found = set()
    for item in FUNC.findall(text):
        found.add(item)
        found.add(short_name(item))
    for token in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", text):
        found.add(token)
    return found


def inventory_rows(lines):
    rows = []
    for parts in table_rows(section(lines, "## Locus inventory")):
        if len(parts) >= 3 and parts[0].startswith("L") and parts[0][1:].isdigit():
            locus, kind = parts[1], parts[2]
        elif len(parts) >= 2:
            locus, kind = parts[0], parts[1]
        else:
            continue
        rows.append((locus_name(locus), kind))
    return rows


def multi_rows(lines):
    rows = []
    for parts in table_rows(section(lines, "## Multi-locus rules")):
        if len(parts) < 3:
            continue
        rows.append((parts[0], parts[1], parts[2]))
    return rows


def helper_only(tags, helper):
    text = tags.lower()
    if "independent" in text:
        return False
    return "delegates" in text and helper.lower() in text.replace("`", "")


def check(workdir):
    path = os.path.join(workdir, "02-context.md")
    if not os.path.isfile(path):
        die("02-context.md is missing")
    with open(path, encoding="utf-8") as handle:
        lines = handle.read().splitlines()

    inventory = inventory_rows(lines)
    if not inventory:
        die("## Locus inventory has no rows")
    pairs = multi_rows(lines)
    if not pairs:
        die("## Multi-locus rules has no rows")

    problems = []
    callers = {}
    for locus, kind in inventory:
        if not RULEISH.search(kind):
            continue
        delegated = DELEGATES.search(kind)
        later = THEN.search(kind)
        tagged = bool(delegated or INDEPENDENT.search(kind))
        if not tagged:
            problems.append(
                "%s: Rule-implementation kind must name `delegates → <helper>` or `independent`"
                % locus
            )
            continue
        if delegated:
            helper = delegated.group(1)
            callers.setdefault(helper, []).append((locus, later.group(1) if later else ""))

    pair_text = [(" ".join(row), row[2]) for row in pairs]
    for helper, sites in sorted(callers.items()):
        later_sites = [(locus, then) for locus, then in sites if then]
        if len(sites) < 2 or not later_sites:
            continue
        names = [short_name(locus) for locus, _then in sites]
        closed = False
        for text, tags in pair_text:
            present = names_in(text)
            if all(name in present for name in names) and not helper_only(tags, helper):
                closed = True
                break
        if not closed:
            problems.append(
                "%s: later pair after shared helper is missing from ## Multi-locus rules (%s)"
                % (helper, ", ".join(names))
            )

    if problems:
        for line in problems:
            print(line)
        return 1
    print("ok helpers=%d pairs=%d" % (len(callers), len(pairs)))
    return 0


def main(argv):
    if len(argv) != 2 or argv[1] != "check":
        die("usage: locus-pairs.py <workdir> check", 2)
    return check(os.path.abspath(argv[0]))


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

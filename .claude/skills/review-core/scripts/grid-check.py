#!/usr/bin/env python3
"""grid-check.py: a clean verdict leaves nothing over, and every proposed experiment has an outcome.

    grid-check.py <workdir> check
        exit 0 when every proposal has an outcome and every leftover clean row has been re-read;
        exit 1 with one line per problem. Also prints the leftover clean rows, for a second read.

What it checks (design-code-review-v2, Coverage ledger):

    - `clean` means the check found nothing left over. A note that admits a shortfall, a missing
      test, or something unmeasured is listed. Step 4 re-reads each listed row and writes the
      result under `## Grid re-read` in 04-verification.md:
          | file | checklist item | locus | result |
          result is `kept clean: <what was checked>` or `changed to <verdict>`.
      A row whose result starts with `changed to` must no longer be `clean` in the role file.
    - every proposal under `## Proposed edge-case experiments` has an outcome in 04-experiments.md.
      The proposal id is `<role>-<n>` (security-5). The outcome is Confirmed, Disproved, Blocked,
      or `not run (<reason>)`. The reason names why the experiment could not run.
    - a verdict `measure → <id>` names an experiment that has one of those outcomes.

Needs python3 (3.7+).
"""

import os
import re
import sys

ROLE_FILE = re.compile(r"^03-([a-z0-9-]+)\.md$")
HEADING = re.compile(r"^## ")
PROPOSALS = "## Proposed edge-case experiments"
PROPOSAL = re.compile(r"^(\d+)\.\s+(.*)$")
# The same list written as a table: `| E4 | text | … |` or `| architect-4 | text | … |`.
PROPOSAL_ROW = re.compile(r"^\|\s*`?[A-Za-z-]*?(\d+)`?\s*\|\s*([^|]+)\|")
BOLD = re.compile(r"\*\*([^*]+)\*\*")
OUTCOME = re.compile(
    r"\b(Confirmed|Disproved|Blocked)\b|not run\s*\(([^)]+)\)",
    re.I,
)
MEASURE = re.compile(r"^measure\s*→\s*(\S+)", re.I)
CLEAN = re.compile(r"^(clean|handled)\b", re.I)
# Phrases that admit the check left something over. "no test" is omitted: a pin note
# says "no test fails", which is a result. "not run" is omitted: "does not run" is a
# statement of control flow, and an unrun experiment is caught by the proposal check.
LEFTOVER = re.compile(
    r"residual|no dedicated|untested|not measured|unmeasured|missing test|"
    r"\bnot checked\b|\bnot verified\b|no sim test",
    re.I,
)
GRID_REREAD = "## Grid re-read"
CHANGED = re.compile(r"^changed to\s+(.+)$", re.I)
KEPT = re.compile(r"^kept clean:\s*\S", re.I)


def die(message, code=1):
    sys.stderr.write("grid-check: %s\n" % message)
    sys.exit(code)


def cells(line):
    return [cell.strip() for cell in re.split(r"(?<!\\)\|", line.strip().strip("|"))]


def section(lines, title):
    """Lines of one ## section, without the heading."""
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


def role_files(workdir):
    found = []
    for name in sorted(os.listdir(workdir)):
        match = ROLE_FILE.match(name)
        if match:
            found.append((match.group(1), os.path.join(workdir, name)))
    return found


def read(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read().splitlines()


def proposals(role, lines):
    """[(id, title, text)] from the proposed-experiments section."""
    found = []
    for line in section(lines, PROPOSALS):
        row = PROPOSAL_ROW.match(line.strip())
        if row:
            text = row.group(2).strip()
            found.append(("%s-%s" % (role, row.group(1)), text[:40], text))
            continue
        match = PROPOSAL.match(line.strip())
        if not match:
            continue
        text = match.group(2).strip()
        bold = BOLD.search(text)
        title = bold.group(1).strip().rstrip(".:") if bold else text[:40]
        found.append(("%s-%s" % (role, match.group(1)), title, text))
    return found


def grid_rows(lines):
    """[(item, locus, verdict, note)] from the CHECKED table."""
    rows = []
    body = section(lines, "## CHECKED")
    for line in body:
        if not line.startswith("|"):
            continue
        parts = cells(line)
        if len(parts) < 3 or parts[0].startswith("---") or parts[0] in ("checklist item", "event"):
            continue
        item, locus, verdict = parts[0], parts[1], parts[2]
        note = parts[3] if len(parts) > 3 else ""
        rows.append((item, locus, verdict, note))
    return rows


def outcome_near(text, needle):
    """The outcome written on the same line as needle, or on the next line."""
    lines = text.splitlines()
    needle_l = needle.lower()
    for index, line in enumerate(lines):
        if needle_l not in line.lower():
            continue
        window = line
        if index + 1 < len(lines):
            window += " " + lines[index + 1]
        match = OUTCOME.search(window)
        if match:
            if match.group(1):
                return match.group(1)
            reason = (match.group(2) or "").strip()
            if not reason or re.search(r"grid said clean|said clean", reason, re.I):
                return None
            return "not run"
    return None


def proposal_outcome(experiments, proposal_id, title):
    found = outcome_near(experiments, proposal_id)
    if found:
        return found
    if title and len(title) >= 6:
        return outcome_near(experiments, title)
    return None


def reread_rows(verification):
    """{(file, item, locus): result} from ## Grid re-read."""
    found = {}
    for line in section(verification, GRID_REREAD):
        if not line.startswith("|"):
            continue
        parts = cells(line)
        if len(parts) < 4 or parts[0] in ("file",) or parts[0].startswith("---"):
            continue
        found[(parts[0], parts[1], parts[2])] = parts[3]
    return found


def check(workdir):
    if not os.path.isdir(workdir):
        die("no work directory %s" % workdir, 2)
    roles = role_files(workdir)
    if not roles:
        die("no 03-<role>.md files in %s" % workdir, 2)

    experiments_path = os.path.join(workdir, "04-experiments.md")
    verification_path = os.path.join(workdir, "04-verification.md")
    experiments = ""
    if os.path.isfile(experiments_path):
        with open(experiments_path, encoding="utf-8") as handle:
            experiments = handle.read()
    verification = []
    if os.path.isfile(verification_path):
        verification = read(verification_path)

    problems = []
    leftovers = []
    proposed = []

    for role, path in roles:
        lines = read(path)
        name = os.path.basename(path)
        listed = proposals(role, lines)
        written = " ".join(section(lines, PROPOSALS)).strip()
        if written and not listed and not re.match(r"(none|no )", written, re.I):
            problems.append("%s: the proposed experiments cannot be read; number them `1.`, `2.`, …" % name)
        for proposal_id, title, _text in listed:
            proposed.append((proposal_id, title, name))
        for item, locus, verdict, note in grid_rows(lines):
            measure = MEASURE.match(verdict)
            if measure:
                exp_id = measure.group(1).strip("`")
                if not experiments:
                    problems.append("%s: %s / %s is measure → %s, and 04-experiments.md is missing"
                                    % (name, item, locus, exp_id))
                elif not outcome_near(experiments, exp_id):
                    problems.append("%s: %s / %s is measure → %s, which has no outcome"
                                    % (name, item, locus, exp_id))
            if CLEAN.match(verdict) and LEFTOVER.search(note or ""):
                leftovers.append((name, item, locus, verdict, note))

    if proposed and not experiments:
        problems.append("04-experiments.md is missing; every proposed experiment needs an outcome")
    for proposal_id, title, name in proposed:
        if experiments and not proposal_outcome(experiments, proposal_id, title):
            problems.append("%s: proposal %s (%s) has no outcome in 04-experiments.md"
                            % (name, proposal_id, title))

    reread = reread_rows(verification)
    print("leftover clean rows: %d" % len(leftovers))
    for name, item, locus, verdict, note in leftovers:
        print("  %s | %s | %s | %s | %s" % (name, item, locus, verdict, note))
        key = (name, item, locus)
        result = reread.get(key)
        if not result:
            problems.append("%s: clean row %s / %s admits a leftover and has no Grid re-read"
                            % (name, item, locus))
            continue
        if KEPT.match(result):
            continue
        changed = CHANGED.match(result)
        if not changed:
            problems.append("%s: Grid re-read of %s / %s is neither `kept clean: …` nor `changed to …`"
                            % (name, item, locus))
            continue
        # The role file must no longer call that row clean.
        still = False
        for role, path in roles:
            if os.path.basename(path) != name:
                continue
            for row_item, row_locus, verdict, _note in grid_rows(read(path)):
                if row_item == item and row_locus == locus and CLEAN.match(verdict):
                    still = True
        if still:
            problems.append("%s: Grid re-read says %s / %s changed, and the row is still clean"
                            % (name, item, locus))

    if problems:
        for line in problems:
            print(line)
        return 1
    print("ok proposals=%d leftover_reread=%d" % (len(proposed), len(leftovers)))
    return 0


def main(argv):
    if len(argv) != 2 or argv[1] != "check":
        die("usage: grid-check.py <workdir> check", 2)
    return check(os.path.abspath(argv[0]))


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

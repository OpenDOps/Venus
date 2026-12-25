#!/usr/bin/env python3
"""experiment-check.py: an experiment on code a framework calls runs through that framework.

    experiment-check.py <workdir> check [--code <reviewed code>]
        exit 0 when 02-frameworks.json is valid and every experiment and oracle states a level that
        its locus allows; exit 1 with one line per problem.
    experiment-check.py <workdir> check --frameworks-only [--code <reviewed code>]
        exit 0 when 02-frameworks.json alone is valid; Step 2 runs this before the role passes.

The rule is design-code-review-v2 Step 4c and oracle.md §2b.

02-frameworks.json (Step 2):

    {
      "why": "...",                                   required when frameworks is []
      "frameworks": [
        {
          "name": "worker",                           the name experiments cite
          "module": "github.com/org/framework@v1.2.3",
          "source": "/abs/path/in/module/cache",      read by the reviewer; must exist
          "entry": "Worker.Run calls app Handle",
          "loci": ["app/handler.go::admit"],          code under review that only this framework calls
          "steps": [{"step": "Flush takes the writer lock", "at": "/abs/path/flush.go:460"}],
          "production": {"Replay": "true", "Size": "5000"},
          "harness": "how a test builds the real framework object"
        }
      ]
    }

04-experiments.md: one `## <id> — <title>` section per experiment with `- key: value` bullets. A pin
experiment (a `mutation:` bullet) and a row that did not run are not checked. Every other row with an
`issue:` other than `none` carries:

    - level: unit | framework | reader
    - where: <file>::<symbol>                         the function the finding is about
    level framework:
    - framework: <name from 02-frameworks.json>
    - steps: the framework steps the test ran, in order
    - deviations: none | <option>=<value> (production <value>) for <precondition>; ...
    - control: PASS (<happy-path test>)              the same harness, normal sequence, passed
    level reader, outcome Confirmed:
    - keeps: no (<why>) | <framework experiment id> | reading </abs/path>:<line>
    outcome Blocked, where in a framework's loci:
    - precondition: shown|ruled out </abs/path>:<line>

tests/<id>/oracle.json of kind negative carries "level": "unit" or "framework", never "reader".

Needs python3 (3.7+).
"""

import argparse
import json
import os
import re
import sys

FRAMEWORKS = "02-frameworks.json"
EXPERIMENTS = "04-experiments.md"
LEVELS = ("unit", "framework", "reader")
ORACLE_LEVELS = ("unit", "framework")
SECTION = re.compile(r"^##\s+(\S+)")
BULLET = re.compile(r"^\s*-\s+([A-Za-z_ -]+?):\s*(.*)$")
OUTCOME = re.compile(r"\b(Confirmed|Disproved|Blocked)\b|not run", re.I)
LOCUS = re.compile(r"^`?([^`:\s]+)::([^`\s]+)`?$")
PLACE = re.compile(r"(/[^\s:`()]+?)(?::(\d+)|::[\w.]+)")
DEVIATION = re.compile(r"\(production [^)]+\)\s+for\s+\S")
NO_ISSUE = ("", "none", "—", "-")


def die(message, code=2):
    sys.stderr.write("experiment-check: %s\n" % message)
    sys.exit(code)


def read_frameworks(workdir, code, problems):
    path = os.path.join(workdir, FRAMEWORKS)
    if not os.path.isfile(path):
        problems.append("%s is missing: Step 2 writes it, with `frameworks: []` and `why` when no framework calls the code" % FRAMEWORKS)
        return {}
    try:
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
    except ValueError as exc:
        problems.append("%s is not valid JSON: %s" % (FRAMEWORKS, exc))
        return {}
    items = data.get("frameworks") if isinstance(data, dict) else None
    if not isinstance(items, list):
        problems.append("%s: `frameworks` must be a list" % FRAMEWORKS)
        return {}
    if not items and not str(data.get("why") or "").strip():
        problems.append("%s: an empty `frameworks` needs `why`" % FRAMEWORKS)
    found = {}
    for index, item in enumerate(items):
        label = "%s frameworks[%d]" % (FRAMEWORKS, index)
        if not isinstance(item, dict):
            problems.append("%s is not an object" % label)
            continue
        name = str(item.get("name") or "").strip()
        if not name:
            problems.append("%s has no `name`" % label)
            continue
        label = "%s framework %s" % (FRAMEWORKS, name)
        if name in found:
            problems.append("%s is listed twice" % label)
        for key in ("module", "entry", "harness"):
            if not str(item.get(key) or "").strip():
                problems.append("%s has no `%s`" % (label, key))
        source = str(item.get("source") or "")
        if not os.path.isabs(source) or not os.path.exists(source):
            problems.append("%s: `source` must be an absolute path that exists, got %r" % (label, source))
        loci = item.get("loci")
        if not isinstance(loci, list) or not loci:
            problems.append("%s: `loci` must list the code it calls, as file::symbol" % label)
            loci = []
        parsed = []
        for locus in loci:
            match = LOCUS.match(str(locus).strip())
            if not match:
                problems.append("%s: locus %r is not file::symbol" % (label, locus))
                continue
            if code and not os.path.isfile(os.path.join(code, match.group(1))):
                problems.append("%s: locus file %s is not in the reviewed code" % (label, match.group(1)))
            parsed.append((match.group(1), match.group(2)))
        steps = item.get("steps")
        if not isinstance(steps, list) or not steps:
            problems.append("%s: `steps` must list the call order, each with `step` and `at`" % label)
            steps = []
        for number, step in enumerate(steps, 1):
            if not isinstance(step, dict) or not str(step.get("step") or "").strip():
                problems.append("%s: step %d has no `step`" % (label, number))
                continue
            problem = place_problem(str(step.get("at") or ""))
            if problem:
                problems.append("%s: step %d `at` %s" % (label, number, problem))
        production = item.get("production")
        if not isinstance(production, dict) or not production:
            problems.append("%s: `production` must name the options that change the call order, with their production values" % label)
        found[name] = parsed
    return found


def place_problem(text):
    """None when text holds an absolute path that exists, followed by :line or ::symbol."""
    match = PLACE.search(text or "")
    if not match:
        return "must be </abs/path>:<line> or </abs/path>::<symbol>, got %r" % text
    if not os.path.exists(match.group(1)):
        return "names %s, which does not exist" % match.group(1)
    return None


def same_locus(left, right):
    left_file, left_symbol = left
    right_file, right_symbol = right
    files = left_file == right_file or left_file.endswith("/" + right_file) or right_file.endswith("/" + left_file)
    return files and left_symbol.split(".")[-1].rstrip("()") == right_symbol.split(".")[-1].rstrip("()")


def framework_of(locus, frameworks):
    for name, loci in frameworks.items():
        if any(same_locus(locus, item) for item in loci):
            return name
    return None


def sections(path):
    """[(id, {key: value})] in file order; a repeated key keeps the first value."""
    if not os.path.isfile(path):
        return []
    found, current = [], None
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            heading = SECTION.match(line)
            if heading:
                current = (heading.group(1), {})
                found.append(current)
                continue
            bullet = BULLET.match(line)
            if current and bullet:
                current[1].setdefault(bullet.group(1).strip().lower(), bullet.group(2).strip())
    return found


def outcome(fields):
    for key in ("outcome", "state"):
        match = OUTCOME.search(fields.get(key, ""))
        if match:
            return match.group(1).capitalize() if match.group(1) else "not run"
    return None


def check_experiments(workdir, frameworks, problems):
    rows = sections(os.path.join(workdir, EXPERIMENTS))
    by_id = {ident: fields for ident, fields in rows}
    for ident, fields in rows:
        result = outcome(fields)
        issue = fields.get("issue", "").strip("` ")
        if "mutation" in fields or result in (None, "not run") or issue.lower() in NO_ISSUE:
            continue
        label = "%s (%s)" % (ident, issue)
        level = fields.get("level", "").strip("` ").lower()
        where = LOCUS.match(fields.get("where", "").strip())
        if not where:
            problems.append("%s has no `where: <file>::<symbol>`" % label)
            continue
        owner = framework_of((where.group(1), where.group(2)), frameworks)
        if result == "Blocked":
            if owner and place_problem(fields.get("precondition", "")):
                problems.append("%s is Blocked on code framework %s calls: `precondition: shown|ruled out </abs/path>:<line>` from the framework's code" % (label, owner))
            elif owner and not re.search(r"\b(shown|ruled out)\b", fields.get("precondition", ""), re.I):
                problems.append("%s: `precondition` must say `shown` or `ruled out`" % label)
            continue
        if level not in LEVELS:
            problems.append("%s has no `level: unit | framework | reader`" % label)
            continue
        if level == "unit" and owner:
            problems.append("%s is level unit, but framework %s calls %s: run it at level framework, or record it as reader" % (label, owner, fields["where"]))
        if level == "framework":
            check_framework_row(label, fields, owner, frameworks, problems)
        if level == "reader" and result == "Confirmed":
            check_reader_keeps(label, fields.get("keeps", ""), by_id, problems)


def check_framework_row(label, fields, owner, frameworks, problems):
    name = fields.get("framework", "").strip("` ")
    if name not in frameworks:
        problems.append("%s: `framework` %r is not in %s" % (label, name, FRAMEWORKS))
    elif owner and owner != name:
        problems.append("%s: %s is called by framework %s, not %s" % (label, fields["where"], owner, name))
    elif not owner:
        problems.append("%s: %s is not in the loci of framework %s" % (label, fields["where"], name))
    if not fields.get("steps"):
        problems.append("%s has no `steps`: the framework steps the test ran, in order" % label)
    deviations = fields.get("deviations", "")
    if not deviations:
        problems.append("%s has no `deviations` (`none`, or each one with its production value and the precondition it serves)" % label)
    elif deviations.strip("` ").lower() != "none":
        for item in [part.strip() for part in deviations.split(";") if part.strip()]:
            if not DEVIATION.search(item):
                problems.append("%s: deviation %r needs `(production <value>) for <precondition>`" % (label, item))
    if not re.search(r"\bPASS\b", fields.get("control", "")):
        problems.append("%s has no `control: PASS (<test>)`: the same harness must pass the normal sequence" % label)


def check_reader_keeps(label, keeps, by_id, problems):
    text = keeps.strip("` ")
    if not text:
        problems.append("%s is a Confirmed reader experiment without `keeps`: it confirms the reader only" % label)
    elif re.match(r"^no\b", text, re.I):
        return
    elif text.lower().startswith("reading"):
        problem = place_problem(text)
        if problem:
            problems.append("%s: `keeps: reading` %s" % (label, problem))
    else:
        other = by_id.get(text.split()[0])
        if other is None:
            problems.append("%s: `keeps` names %r, which is not an experiment" % (label, text))
        elif other.get("level", "").strip("` ").lower() != "framework" or outcome(other) != "Confirmed":
            problems.append("%s: `keeps` names %s, which is not a Confirmed framework experiment" % (label, text.split()[0]))


def check_oracles(workdir, problems):
    root = os.path.join(workdir, "tests")
    if not os.path.isdir(root):
        return
    for issue in sorted(os.listdir(root)):
        path = os.path.join(root, issue, "oracle.json")
        if not os.path.isfile(path):
            continue
        try:
            with open(path, encoding="utf-8") as handle:
                data = json.load(handle)
        except ValueError:
            continue
        if isinstance(data, dict) and data.get("kind") == "negative" and data.get("level") not in ORACLE_LEVELS:
            problems.append("tests/%s/oracle.json: kind negative needs `level` unit or framework, got %r" % (issue, data.get("level")))


def check(args):
    if not os.path.isdir(args.workdir):
        die("%s is not a directory" % args.workdir)
    problems = []
    frameworks = read_frameworks(args.workdir, args.code, problems)
    if not args.frameworks_only:
        check_experiments(args.workdir, frameworks, problems)
        check_oracles(args.workdir, problems)
    for line in problems:
        print(line)
    print("experiment-check: %d framework(s), %d problem(s)" % (len(frameworks), len(problems)))
    return 1 if problems else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("workdir")
    commands = parser.add_subparsers(dest="command", required=True)
    sub = commands.add_parser("check")
    sub.add_argument("--code")
    sub.add_argument("--frameworks-only", action="store_true")
    sub.set_defaults(run=check)
    args = parser.parse_args()
    sys.exit(args.run(args))


if __name__ == "__main__":
    main()

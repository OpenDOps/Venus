#!/usr/bin/env python3
"""challenge.py: the record of the challenge-and-merge phase (challenge.md).

    challenge.py <workdir> init [--review <review-file> | --ids H1,L6-L18] [--force]
        write 04-challenge.json with one empty row per open issue. Without --review or --ids the
        issues come from the findings table of 04-verification.md.
    challenge.py <workdir> check --code <dir> [--review <review-file>]
        exit 0 when every issue has a kind and a result, every closed one points at code that
        exists, every kept one names the callers and tests it read, and every kept defect names
        the calls made before and after its function and why none of them guards it;
        1 with one line per problem. --review also compares the review file with the results.
    challenge.py <workdir> set <id> '<json object>'
        write the fields of one row as soon as it is decided, so a stopped run keeps its results.
    challenge.py <workdir> stop
        after the agent was stopped: every row without a result becomes `keep`, unsettled.
    challenge.py <workdir> render
        write 04-challenge.md from the JSON.

It checks that a pointer exists, not that it is right: the parent reads it. Needs python3 (3.7+).
"""

import argparse
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import review_issues  # noqa: E402

NAME = "04-challenge.json"
RESULTS = ("keep", "overstated", "merge")
SEVERITIES = ("Critical", "High", "Medium", "Low")
REASONS = ("guarded", "covered", "cannot-happen", "unreached", "cost", "excluded", "depends")
ID = r"[A-Z]+\d+"
RANGE = re.compile(r"^([A-Z]+)(\d+)\s*[-–—]\s*(?:[A-Z]+)?(\d+)$")
FINISHED = re.compile(r"\b(overstated|dropped|accepted|done|rejected)\b", re.I)
RUN_LIMIT = re.compile(r"(^|\s)(-timeout[ =]\S+|g?timeout\s+\d+)")
KINDS = ("defect", "test")
ARGUED = ("guarded", "cannot-happen", "unreached", "cost", "covered")
RULE_ID = re.compile(r"\bR\d+\b")
WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]{5,}")
STORED = re.compile(r"^04-stored-values\.(md|json)$")


def die(message, code=2):
    sys.stderr.write("challenge: %s\n" % message)
    sys.exit(code)


def expand(text):
    """["H1", "L6", "L7"] from `H1, L6–L7`."""
    found = []
    for part in re.split(r"[,\s]+(?![-–—])", text.replace("`", "").strip()):
        part = part.strip()
        if not part:
            continue
        match = RANGE.match(part)
        if match:
            prefix, first, last = match.group(1), int(match.group(2)), int(match.group(3))
            found.extend("%s%d" % (prefix, n) for n in range(first, last + 1))
        elif re.match("^%s$" % ID, part):
            found.append(part)
        else:
            return []
    return found


def from_verification(path):
    """[(id, severity)] of the findings table: the first table with `id` and `verdict`."""
    with open(path, encoding="utf-8") as handle:
        lines = handle.read().splitlines()
    head, rows = None, []
    for line in lines:
        if not line.startswith("|"):
            if head and rows:
                break
            head = None
            continue
        cols = review_issues.split_row(line)
        if head is None:
            names = [c.lower() for c in cols]
            head = names if names[0] == "id" and "verdict" in names else []
            continue
        if not head or set("".join(cols)) <= set("-: "):
            continue
        row = dict(zip(head, cols))
        if FINISHED.search(row.get("status") or row["verdict"]):
            continue
        ids = expand(row["id"])
        if not ids:
            die("cannot read the issue id %r in %s" % (row["id"], path))
        context = {"when": row.get("when") or "", "rules": RULE_ID.findall(row.get("rules") or ""),
                   "note": row.get("note") or ""}
        rows.extend((ident, row.get("severity") or None, context) for ident in ids)
    if not rows:
        die("no open issue in a table with `id` and `verdict` in %s; pass --ids" % path)
    return rows


def init(args):
    path = os.path.join(args.workdir, NAME)
    if os.path.exists(path) and not args.force:
        die("%s exists; --force replaces it" % path)
    if args.review:
        rows = [(i["id"], i["severity"], {}) for i in review_issues.parse(args.review) if i["status"] == "Open"]
        source = os.path.basename(args.review)
    elif args.ids:
        rows = [(ident, None, {}) for ident in expand(args.ids)]
        source = "--ids"
        if not rows:
            die("cannot read --ids %r" % args.ids)
    else:
        source = "04-verification.md"
        rows = from_verification(os.path.join(args.workdir, source))
    data = {
        "source": source,
        "scope": [row[0] for row in rows],
        "issues": [dict({"id": i, "kind": None, "severity": s, "result": None, "reason": None, "at": "", "read": [],
                         "why": ""}, **context) for i, s, context in rows],
    }
    save(args.workdir, data)
    print("init: %d issue(s) in %s: %s" % (len(rows), path, ", ".join(data["scope"])))
    return 0


def load(workdir):
    path = os.path.join(workdir, NAME)
    try:
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, ValueError) as exc:
        die("cannot read %s: %s" % (path, exc))


def save(workdir, data):
    path = os.path.join(workdir, NAME)
    temp = path + ".tmp"
    with open(temp, "w", encoding="utf-8") as handle:
        json.dump(data, handle, indent=2, ensure_ascii=False)
        handle.write("\n")
    os.replace(temp, path)


def set_row(args):
    data = load(args.workdir)
    try:
        fields = json.loads(args.fields)
    except ValueError as exc:
        die("the fields are not JSON: %s" % exc)
    if not isinstance(fields, dict) or "id" in fields:
        die("the fields are one JSON object without `id`")
    for row in data["issues"]:
        if row["id"] == args.id:
            row.update(fields)
            row.pop("unsettled", None)
            save(args.workdir, data)
            left = sum(1 for r in data["issues"] if r.get("result") is None)
            print("set %s: %s; %d left" % (args.id, row.get("result"), left))
            return 0
    die("%s is not one of the issues to challenge" % args.id)


def stop(args):
    data = load(args.workdir)
    left = [row for row in data["issues"] if row.get("result") is None]
    for row in left:
        row.update(result="keep", unsettled=True, why="Not settled before the challenge was stopped.")
    save(args.workdir, data)
    print("stop: %d issue(s) left open unsettled%s" % (len(left), ": " + ", ".join(r["id"] for r in left) if left else ""))
    return 0


def place_problem(at, code, workdir=None):
    path, _, symbol = (at or "").partition("::")
    if not path or not symbol:
        return "`at` %r is not `file::symbol`" % at
    full = os.path.join(code, path)
    if workdir and STORED.match(path):
        full = os.path.join(workdir, path)
    if not os.path.isfile(full):
        return "%s is not in the reviewed code" % path
    name = re.split(r"[.:\s(]+", symbol.strip().rstrip("()"))[-1]
    with open(full, encoding="utf-8", errors="replace") as handle:
        if name not in handle.read():
            return "%s is not in %s" % (name, path)
    return None


def run_problem(run, workdir):
    for key in ("command", "log"):
        if not run.get(key):
            return "a run has no `%s`" % key
    if not RUN_LIMIT.search(run["command"]):
        return "run %r has no time limit" % run["command"]
    if not isinstance(run.get("failed"), list):
        return "a run has no `failed` list"
    path = os.path.join(workdir, run["log"])
    if not os.path.isfile(path):
        return "log %s is missing" % run["log"]
    with open(path, encoding="utf-8", errors="replace") as handle:
        log = handle.read()
    if re.search(r"panic: test timed out|timed out after", log):
        return "%s timed out, so it decides nothing" % run["log"]
    for test in run["failed"]:
        if test not in log:
            return "%s does not name the failed test %s" % (run["log"], test)
    return None


def target(row, rows):
    """The row a merge chain ends at."""
    seen = set()
    while row and row.get("result") == "merge" and row["id"] not in seen:
        seen.add(row["id"])
        row = rows.get(row.get("into"))
    return row


def stated_rules(workdir):
    """Ids of the rules 01-rules.md marks `stated`."""
    path = os.path.join(workdir, "01-rules.md")
    if not os.path.isfile(path):
        return set()
    found, head = set(), None
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            if not line.startswith("|"):
                head = None
                continue
            cols = review_issues.split_row(line)
            if head is None:
                head = [c.lower() for c in cols]
                continue
            row = dict(zip(head, cols))
            if row.get("basis", "").strip().lower() == "stated" and RULE_ID.fullmatch(row.get("id", "").strip()):
                found.add(row["id"].strip())
    return found


def proved(row):
    reason = row.get("reason")
    if reason == "covered":
        return bool((row.get("run") or {}).get("failed"))
    return reason not in ARGUED


def person_flags(row, stated):
    if row.get("severity") in ("Critical", "High"):
        return ["%s, closed on %s" % (row["severity"], "an argument" if not proved(row) else "a run")]
    return []


def second_key_flags(row, stated):
    """Why a close below High needs `defend issues`, beyond the default."""
    if proved(row):
        return []
    flags = []
    if row.get("severity") == "Medium":
        flags.append("Medium, closed on an argument")
    cited = sorted(set(row.get("rules") or []) & stated) + ([row["stated_rule"]] if row.get("stated_rule") else [])
    if cited:
        flags.append("it cites %s, stated by the change" % ", ".join(cited))
    if row.get("reason") == "guarded" and "latent" in (row.get("when") or "").lower():
        flags.append("it is Latent, so the review already counted a guard")
    return flags


def named_guard(row):
    """The guard's type or function when the verification note or `when` already names it."""
    symbol = (row.get("at") or "").partition("::")[2]
    first = re.split(r"[.(\s]", symbol.strip())[0]
    text = "%s %s" % (row.get("when") or "", row.get("note") or "")
    return first if WORD.fullmatch(first or "") and re.search(r"\b%s\b" % re.escape(first), text) else None


def check_row(row, rows, workdir, code, stated=frozenset()):
    ident, result = row["id"], row.get("result")
    if result not in RESULTS:
        return ["%s has no result" % ident]
    if len((row.get("why") or "").strip()) < 12:
        return ["%s has no `why`" % ident]
    if row.get("unsettled"):
        return [] if result == "keep" else ["%s is unsettled and not `keep`" % ident]
    found = []
    if row.get("kind") not in KINDS:
        found.append("%s has kind %r; use %s" % (ident, row.get("kind"), " or ".join(KINDS)))
    if row.get("run"):
        problem = run_problem(row["run"], workdir)
        if problem:
            found.append("%s: %s" % (ident, problem))

    if result == "merge":
        end = target(row, rows)
        if row.get("into") not in rows or row.get("into") == ident or end is None or end.get("result") == "merge":
            found.append("%s is merged into %r, which is not another challenged issue" % (ident, row.get("into")))
        for key in ("flow", "test"):
            if not (row.get(key) or "").strip():
                found.append("%s is merged and has no `%s`" % (ident, key))
        return found

    if row.get("severity") not in SEVERITIES:
        found.append("%s has severity %r" % (ident, row.get("severity")))
    closed = [d for d in row.get("depends_on") or []
              if (target(rows.get(d), rows) or {}).get("result") == "overstated"]

    if result == "overstated":
        reason = row.get("reason")
        if reason not in REASONS:
            found.append("%s is overstated with reason %r; use %s" % (ident, reason, ", ".join(REASONS)))
        elif reason == "depends":
            if not closed:
                found.append("%s is `depends`, and nothing in `depends_on` is closed" % ident)
        else:
            problem = place_problem(row.get("at"), code, workdir if reason == "excluded" else None)
            if problem:
                found.append("%s: %s" % (ident, problem))
        if reason == "guarded" and row.get("stated_rule"):
            found.append("%s breaks %s, a rule the change states: a guard elsewhere lowers the severity, it does not close the issue"
                         % (ident, row["stated_rule"]))
        named = named_guard(row)
        if reason == "guarded" and named:
            found.append("%s: the finding already names %s, so that guard is why it is Latent and cannot close it" % (ident, named))
        if row.get("needs_person") or row.get("ruling") or reason == "depends":
            return found
        flags = person_flags(row, stated)
        if flags:
            found.append("%s goes to a person (%s): set `needs_person`" % (ident, "; ".join(flags)))
        elif (row.get("defense") or {}).get("result") == "reopen":
            found.append("%s was reopened by `defend issues`: set it to `keep`" % ident)
        elif (row.get("defense") or {}).get("result") != "upheld":
            why = second_key_flags(row, stated)
            found.append("%s closes without a person%s: it needs `defense` upheld by `defend issues`"
                         % (ident, " (%s)" % "; ".join(why) if why else ""))
        return found

    if closed:
        found.append("%s is kept and depends on %s, which is closed" % (ident, ", ".join(closed)))
    read = row.get("read")
    if not isinstance(read, list) or len(read) < 2:
        found.append("%s is kept without `read`: name the callers and tests read, at least two" % ident)
    else:
        for place in read:
            problem = place_problem(place, code)
            if problem:
                found.append("%s read: %s" % (ident, problem))
    if row.get("kind") == "defect":
        before = row.get("before")
        if not isinstance(before, list):
            found.append("%s is a kept defect without `before`: for each call the caller makes before the function, "
                         "the check looked for and the line that lacks it, or [] when there is none" % ident)
        else:
            for item in before:
                problem = place_problem((item or {}).get("at") if isinstance(item, dict) else None, code)
                if problem or not (item.get("call") and item.get("looked_for")):
                    found.append("%s before: each entry needs `call`, `looked_for` and `at` = file::symbol in the code%s"
                                 % (ident, " (%s)" % problem if problem else ""))
        after = row.get("after")
        if not isinstance(after, list):
            found.append("%s is a kept defect without `after`: for each call the caller makes after the function, "
                         "and for the caller's failure path, the check looked for and the line that lacks it, "
                         "or [] when nothing runs after it and a failed call keeps its writes" % ident)
        else:
            for item in after:
                problem = place_problem((item or {}).get("at") if isinstance(item, dict) else None, code)
                if problem or not (item.get("call") and item.get("looked_for")):
                    found.append("%s after: each entry needs `call`, `looked_for` and `at` = file::symbol in the code%s"
                                 % (ident, " (%s)" % problem if problem else ""))
    if row.get("kind") == "test":
        defect = row.get("defect")
        if defect != "none" and defect not in rows:
            found.append("%s is a kept test: `defect` names the issue it would catch, or `none`" % ident)
        elif defect != "none" and (target(rows[defect], rows) or {}).get("result") == "overstated":
            found.append("%s tests %s, which is closed: it closes as `depends`" % (ident, defect))
        elif defect != "none" and defect != ident and rows[defect].get("result") == "keep":
            found.append("%s tests %s, which stays: merge it into %s" % (ident, defect, defect))
    return found


def check_review(rows, path):
    found = []
    issues = {i["id"]: i for i in review_issues.parse(path)}
    for ident, issue in issues.items():
        if issue["status"] == "Open" and ident not in rows:
            found.append("%s is Open in the review and was never challenged" % ident)
    for ident, row in rows.items():
        issue = issues.get(ident)
        if issue is None:
            found.append("%s is not in the review" % ident)
            continue
        status, end = issue["status"], target(row, rows)
        if row["result"] == "merge":
            if not re.search(r"merged into \[?%s\b" % re.escape(row["into"]), issue["status_text"]):
                found.append("%s must be `Done (merged into %s)`, and is %s" % (ident, row["into"], status))
        elif row["result"] == "overstated" and not row.get("needs_person"):
            if status != "Overstated":
                found.append("%s is overstated, and is %s in the review" % (ident, status))
        else:
            if status == "Overstated" and not row.get("person"):
                found.append("%s is Overstated in the review, and the challenge did not close it" % ident)
            if status == "Open" and issue["severity"] != end["severity"]:
                found.append("%s is %s in the review and %s here" % (ident, issue["severity"], end["severity"]))
    return found


def check(args):
    data = load(args.workdir)
    if not os.path.isdir(args.code):
        die("no code directory %s" % args.code)
    rows, found, stated = {}, [], stated_rules(args.workdir)
    for row in data.get("issues") or []:
        if row.get("id") in rows:
            found.append("%s has two rows" % row["id"])
        rows[row.get("id")] = row
    for ident in data.get("scope") or []:
        if ident not in rows:
            found.append("%s has no row" % ident)
    for row in rows.values():
        if row["id"] not in data["scope"]:
            found.append("%s is not one of the issues to challenge" % row["id"])
        found.extend(check_row(row, rows, args.workdir, args.code, stated))
    if args.review and not found:
        found.extend(check_review(rows, args.review))
    for line in found:
        print(line)
    if found:
        print("challenge: %d problem(s)" % len(found))
        return 1
    print("challenge: ok, %s" % counts(rows.values()))
    return 0


def counts(rows):
    rows = list(rows)
    person = sum(1 for r in rows if r["result"] == "overstated" and r.get("needs_person"))
    over = sum(1 for r in rows if r["result"] == "overstated") - person
    text = "%d issues: %d kept, %d merged, %d overstated, %d for a person" % (
        len(rows), sum(1 for r in rows if r["result"] == "keep"),
        sum(1 for r in rows if r["result"] == "merge"), over, person)
    unsettled = sum(1 for r in rows if r.get("unsettled"))
    return text + (" (%d kept unsettled)" % unsettled if unsettled else "")


def cell(text):
    return re.sub(r"\s+", " ", str(text or "—")).replace("|", "\\|").strip()


def render(args):
    data = load(args.workdir)
    rows = data["issues"]
    if any(row.get("result") not in RESULTS for row in rows):
        die("a row has no result; run check first", 1)
    out = ["# Challenge and merge", "", "Generated by `challenge.py render` from `%s`. Issues from %s. %s." % (
        NAME, data["source"], counts(rows)), "", "| issue | result | severity | at | why |", "| --- | --- | --- | --- | --- |"]
    for row in rows:
        result = row["result"]
        if row.get("unsettled"):
            result = "keep (unsettled)"
        elif result == "merge":
            result = "merge into %s" % row["into"]
        elif result == "overstated":
            result = "overstated (%s)%s" % (row["reason"], ", for a person" if row.get("needs_person") else "")
        why = row["why"]
        if row.get("run"):
            run = row["run"]
            why += " Run: `%s` → %s ([log](%s))." % (run["command"], ", ".join(run["failed"]) or "every test passed", run["log"])
        if result.startswith("merge"):
            why += " Flow: %s Test: %s" % (row["flow"], row["test"])
        out.append("| %s | %s | %s | %s | %s |" % (row["id"], cell(result), cell(row.get("severity")),
                                                   cell("`%s`" % row["at"] if row.get("at") else ""), cell(why)))
    path = os.path.join(args.workdir, "04-challenge.md")
    with open(path, "w", encoding="utf-8") as handle:
        handle.write("\n".join(out) + "\n")
    print("wrote %s: %s" % (path, counts(rows)))
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("workdir")
    commands = parser.add_subparsers(dest="command", required=True)
    sub = commands.add_parser("init")
    sub.add_argument("--review")
    sub.add_argument("--ids")
    sub.add_argument("--force", action="store_true")
    sub.set_defaults(run=init)
    sub = commands.add_parser("check")
    sub.add_argument("--code", required=True)
    sub.add_argument("--review")
    sub.set_defaults(run=check)
    sub = commands.add_parser("set")
    sub.add_argument("id")
    sub.add_argument("fields")
    sub.set_defaults(run=set_row)
    commands.add_parser("stop").set_defaults(run=stop)
    commands.add_parser("render").set_defaults(run=render)
    args = parser.parse_args()
    if not os.path.isdir(args.workdir):
        die("no work directory %s" % args.workdir)
    try:
        return args.run(args)
    except review_issues.ReviewError as exc:
        die(str(exc))


if __name__ == "__main__":
    sys.exit(main())

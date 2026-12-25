#!/usr/bin/env python3
"""issue-closure.py: find the issues that another issue's fix closed, reopened, or left open.

The rule is closure.md. A closure is noticed by running the other issues' oracles before and after
the fix; a passing oracle is a candidate, and a person or the parent reads the code before the issue
is closed.

    issue-closure.py <workdir> check
        validate tests/<id>/oracle.json and 04-links.json; list the related pairs with no relation.
    issue-closure.py <workdir> run --before <ref> --after <ref> [--fix L3[,L7]] [--only L1,...]
                                   [--timeout N] [--runner "<template>"] [--repo <dir>]
        run every other issue's oracle at both commits, in the worktree <workdir>/closure-wt, and
        write one closure to 09-closures.json and 09-closures.md. Without --fix the range is a push
        with unknown parts: the result says what closed, not which change closed it.
    issue-closure.py <workdir> resolve <issue> --verdict <v> --evidence "<what the code shows>"
                                   [--closure N]
        record the reading of one pending row. Verdicts by row:
            candidate   closed | hidden | open
            regression  reopened | holds
            reread      closed | open | reopened | holds
    issue-closure.py <workdir> status
        exit 1 while a row is pending, or while the review file disagrees with a verdict.
    issue-closure.py <workdir> clean
        remove the worktree. The records and logs stay.

tests/<id>/oracle.json:

    {
      "issue": "L3",
      "kind": "negative",                       negative | pin
      "level": "framework",                     unit | framework; checked by experiment-check.py
      "files": {"x_test.go": "app/x_test.go"},  scratch file -> its place in the repository;
                                                {} once the test is in the repository
      "cwd": "app",                             where the command runs, from the repository root
      "command": "<the project's test runner> -run '^TestX$'",
      "expect_run": "--- (PASS|FAIL): TestX",   regex: the output that shows the test ran
      "expect_fail": "returned nil"             regex: the recorded failure (kind negative)
    }

04-links.json, a list of:

    {"fix": "L3", "other": "L1", "relation": "closes" | "partly closes", "why": "..."}
    {"issues": ["L1", "L3"], "relation": "independent" | "conflicts", "why": "..."}

The checkout is never edited. The code of a PR author who is not a member runs only through --runner,
a container command with {root}, {cwd} and {command} in it. Needs python3 (3.7+) and git.
"""

import argparse
import datetime
import hashlib
import itertools
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys

import review_issues

RECORD = "09-closures.json"
REPORT = "09-closures.md"
LOGS = "09-closure-logs"
LINKS = "04-links.json"
WORKTREE = "closure-wt"
KINDS = ("negative", "pin")
DIRECTED = ("closes", "partly closes")
MUTUAL = ("independent", "conflicts")
VERDICTS = {
    "candidate": ("closed", "hidden", "open"),
    "regression": ("reopened", "holds"),
    "reread": ("closed", "open", "reopened", "holds"),
}
FILE_TOKEN = re.compile(r"[\w./-]*\w\.[A-Za-z]\w{0,9}\b")


def die(message, code=2):
    sys.stderr.write("issue-closure: %s\n" % message)
    sys.exit(code)


def git(*args, cwd, check=True):
    result = subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True)
    if check and result.returncode != 0:
        die("git %s failed: %s" % (" ".join(args), result.stderr.decode(errors="replace").strip()))
    return result.stdout.decode(errors="replace").strip() if result.returncode == 0 else None


def read_json(path, default):
    if not os.path.exists(path):
        return default
    try:
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except ValueError as exc:
        die("%s is not valid JSON: %s" % (os.path.basename(path), exc))


def write_text(path, text):
    temp = path + ".tmp"
    with open(temp, "w", encoding="utf-8") as handle:
        handle.write(text)
    os.replace(temp, path)


def review_file(workdir):
    run = os.path.join(workdir, "00-run.md")
    if os.path.isfile(run):
        with open(run, encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("review:"):
                    path = line.split(":", 1)[1].strip()
                    for candidate in (path, os.path.join(workdir, path)):
                        if path and os.path.isfile(candidate):
                            return candidate
    candidate = os.path.join(workdir, "review.md")
    if os.path.isfile(candidate):
        return candidate
    die("review file not found; the `review:` line of 00-run.md must name it")


def load_issues(workdir):
    try:
        return review_issues.parse(review_file(workdir))
    except review_issues.ReviewError as exc:
        die(str(exc))


def finished(issue):
    return issue["status"] in review_issues.FINISHED


# --- oracles ---------------------------------------------------------------------------------------

def inside(path):
    norm = os.path.normpath(path)
    return bool(path) and not os.path.isabs(path) and norm != ".." and not norm.startswith(".." + os.sep)


def load_oracle(workdir, issue_id):
    """(oracle or None, problems). None with no problems: the issue keeps no runnable proof."""
    folder = os.path.join(workdir, "tests", issue_id)
    path = os.path.join(folder, "oracle.json")
    if not os.path.isdir(folder):
        return None, []
    if not os.path.isfile(path):
        return None, ["tests/%s/ has no oracle.json" % issue_id]
    data, bad = read_json(path, None), []
    if not isinstance(data, dict):
        return None, ["tests/%s/oracle.json is not an object" % issue_id]
    if data.get("issue") != issue_id:
        bad.append("`issue` is not %s" % issue_id)
    if data.get("kind") not in KINDS:
        bad.append("`kind` must be negative or pin")
    if not isinstance(data.get("command"), str) or not data["command"].strip():
        bad.append("`command` is missing")
    if not isinstance(data.get("cwd", "."), str) or not inside(data.get("cwd", ".")):
        bad.append("`cwd` leaves the repository")
    wanted = ["expect_run"] + (["expect_fail"] if data.get("kind") == "negative" else [])
    for key in wanted:
        if not isinstance(data.get(key), str) or not data[key]:
            bad.append("`%s` is missing" % key)
    for key in ("expect_run", "expect_fail"):
        try:
            re.compile(data.get(key) or "")
        except (re.error, TypeError) as exc:
            bad.append("`%s` is not a regex: %s" % (key, exc))
    files = data.get("files")
    if not isinstance(files, dict):
        bad.append("`files` must be an object ({} when the test is in the repository)")
        files = {}
    for source, target in files.items():
        if not inside(source) or not os.path.isfile(os.path.join(folder, source)):
            bad.append("file %s is not in tests/%s/" % (source, issue_id))
        if not isinstance(target, str) or not inside(target):
            bad.append("target %s leaves the repository" % target)
    if bad:
        return None, ["tests/%s/oracle.json: %s" % (issue_id, item) for item in bad]
    data["folder"] = folder
    return data, []


def oracle_digest(oracle):
    sha = hashlib.sha256()
    keep = {key: value for key, value in oracle.items() if key != "folder"}
    sha.update(json.dumps(keep, sort_keys=True).encode("utf-8"))
    for source in sorted(oracle["files"]):
        with open(os.path.join(oracle["folder"], source), "rb") as handle:
            sha.update(handle.read())
    return sha.hexdigest()[:16]


# --- links -----------------------------------------------------------------------------------------

def shared(first, second):
    """What two issues have in common: a decision, a register rule, or a function."""
    def names(issue):
        rules = set(re.findall(r"\bR\d+\b", issue["where"]))
        functions = set()
        for token in re.findall(r"`([^`]+)`", issue["where"]):
            if re.fullmatch(r"[\w.:]+(?:\(\))?", token) and not re.search(r"\.[a-z]{1,5}$", token):
                functions.add(token.rstrip("()"))
        return set(issue["decisions"]) | rules | functions
    return sorted(names(first) & names(second))


def check_links(workdir, issues):
    known = {issue["id"]: issue for issue in issues}
    links = read_json(os.path.join(workdir, LINKS), [])
    if not isinstance(links, list):
        return ["%s must be a list" % LINKS]
    bad, covered = [], set()
    for index, link in enumerate(links, 1):
        name = "%s row %d" % (LINKS, index)
        if not isinstance(link, dict):
            bad.append("%s is not an object" % name)
            continue
        relation = link.get("relation")
        if relation in DIRECTED:
            ids = [link.get("fix"), link.get("other")]
        elif relation in MUTUAL:
            ids = link.get("issues") if isinstance(link.get("issues"), list) else []
        else:
            bad.append("%s has unknown relation %r" % (name, relation))
            continue
        if len(ids) < 2 or len(set(map(str, ids))) != len(ids):
            bad.append("%s needs two different issues" % name)
        for ident in ids:
            if ident not in known:
                bad.append("%s names %s, which is not in the review" % (name, ident))
        if not str(link.get("why") or "").strip():
            bad.append("%s has no `why`" % name)
        covered.update(frozenset(pair) for pair in itertools.combinations(map(str, ids), 2))
    for first, second in itertools.combinations([i for i in issues if not finished(i)], 2):
        common = shared(first, second)
        if common and frozenset((first["id"], second["id"])) not in covered:
            bad.append("%s and %s share %s: no relation recorded in %s"
                       % (first["id"], second["id"], ", ".join(common), LINKS))
    return bad


def predicted(workdir, fixes, issue_id):
    for link in read_json(os.path.join(workdir, LINKS), []):
        relation = link.get("relation")
        if relation in DIRECTED and link.get("fix") in fixes and link.get("other") == issue_id:
            return relation
        if relation in MUTUAL and issue_id in link.get("issues", []) and set(fixes) & set(link["issues"]):
            return relation
    return ""


def cmd_check(workdir, _args):
    issues = load_issues(workdir)
    bad, unrunnable = [], []
    for issue in issues:
        oracle, problems = load_oracle(workdir, issue["id"])
        bad += problems
        if oracle and issue["oracle_kind"] in KINDS and oracle["kind"] != issue["oracle_kind"]:
            bad.append("tests/%s/oracle.json: kind %s, but the Test line says %s"
                       % (issue["id"], oracle["kind"], issue["oracle_kind"]))
        if oracle is None and not problems and not finished(issue):
            unrunnable.append(issue["id"])
    bad += check_links(workdir, issues)
    if unrunnable:
        print("no runnable oracle, re-read when a fix touches them: %s" % ", ".join(unrunnable))
    for line in bad:
        print(line)
    print("check: %s" % ("%d problem(s)" % len(bad) if bad else "ok"))
    return 1 if bad else 0


# --- running ---------------------------------------------------------------------------------------

def own_worktree(path):
    """True only when `path` is itself a worktree root, so no git command can reach the checkout."""
    if not os.path.isdir(path):
        return False
    top = git("rev-parse", "--show-toplevel", cwd=path, check=False)
    return bool(top) and os.path.realpath(top) == os.path.realpath(path)


def prepare(root, path, sha):
    if not own_worktree(path):
        if os.path.exists(path) and os.listdir(path):
            die("%s exists and is not a worktree; remove it first" % path)
        git("worktree", "prune", cwd=root)
        git("worktree", "add", "--detach", path, sha, cwd=root)
    git("checkout", "--quiet", "--force", "--detach", sha, cwd=path)
    git("clean", "-fdq", cwd=path)


def execute(oracle, path, runner, timeout):
    """(outcome, reason, output): outcome is pass, fail or unknown."""
    placed = []
    root = os.path.realpath(path)
    try:
        for source, target in oracle["files"].items():
            full = os.path.join(path, target)
            if os.path.lexists(full):
                return "unknown", "%s already exists at this commit" % target, ""
            os.makedirs(os.path.dirname(full), exist_ok=True)
            if not os.path.realpath(full).startswith(root + os.sep):
                return "unknown", "%s leaves the worktree" % target, ""
            shutil.copyfile(os.path.join(oracle["folder"], source), full)
            placed.append(full)
        rel = os.path.normpath(oracle.get("cwd", "."))
        cwd = os.path.join(path, rel)
        if not os.path.isdir(cwd):
            return "unknown", "%s does not exist at this commit" % rel, ""
        command = oracle["command"]
        if runner:
            command = (runner.replace("{root}", shlex.quote(root)).replace("{cwd}", shlex.quote(rel))
                       .replace("{command}", shlex.quote(command)))
        process = subprocess.Popen(["bash", "-c", command], cwd=cwd, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            raw, _ = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            raw, _ = process.communicate()
            return "unknown", "no result after %d s" % timeout, raw.decode(errors="replace")
        output = raw.decode(errors="replace")
        if not re.search(oracle["expect_run"], output, re.M):
            return "unknown", "exit %d and no sign that the test ran" % process.returncode, output
        if process.returncode == 0:
            return "pass", "", output
        if oracle.get("expect_fail") and not re.search(oracle["expect_fail"], output, re.M):
            return "unknown", "fails, but not with the recorded failure", output
        return "fail", "", output
    finally:
        for full in placed:
            if os.path.lexists(full):
                os.remove(full)


def touched(issue, changed, tree):
    """The changed files the issue's section names; None when it names no file of the repository."""
    names = {token.lstrip("./") for token in FILE_TOKEN.findall(issue["text"]) if ".review-work" not in token}
    named = {path for path in tree if any(path == n or path.endswith("/" + n) for n in names if n)}
    return sorted(named & set(changed)) if named else None


def classify(issue, oracle, before, after, hits):
    """(class, reason). candidate, regression and reread wait for a reading."""
    near = hits is None or bool(hits)
    where = "the review names no file" if hits is None else "the change touches %s" % ", ".join(hits or [])
    if oracle is None:
        return ("reread", "no runnable oracle; " + where) if near else ("untouched", "")
    if "unknown" in (before[0], after[0]):
        side = "before" if before[0] == "unknown" else "after"
        return "reread", "%s: %s" % (side, (before if side == "before" else after)[1])
    done = finished(issue)
    pair = (before[0], after[0])
    if pair == ("fail", "pass"):
        return ("holds", "") if done else ("candidate", "the oracle failed before and passes now")
    if pair == ("pass", "fail"):
        return "regression", "the oracle passed before and fails now"
    if pair == ("fail", "fail"):
        return ("reread", "finished, but its oracle fails") if done else ("open", "the oracle still fails")
    if issue["status"] in ("Accepted", "Overstated"):
        return ("reread", "its reason may no longer hold; " + where) if near else ("holds", "")
    if done:
        return "holds", ""
    if oracle["kind"] == "pin":
        return ("reread", "a pin passes either way; " + where) if near else ("untouched", "")
    return "reread", "not finished, but its oracle passes at both commits"


def cmd_run(workdir, args):
    issues = load_issues(workdir)
    ids = {issue["id"] for issue in issues}
    fixes = [item for item in (args.fix or "").split(",") if item]
    only = [item for item in (args.only or "").split(",") if item]
    for ident in fixes + only:
        if ident not in ids:
            die("%s is not in the review" % ident)
    change = os.path.join(workdir, "00-change.md")
    if os.path.isfile(change) and not args.runner:
        with open(change, encoding="utf-8") as handle:
            if "**not a member**" in handle.read():
                die("the PR author is not a member: pass --runner with a container command (change-source.md)")
    if args.runner and "{command}" not in args.runner:
        die("--runner needs {command}")
    root = git("rev-parse", "--show-toplevel", cwd=args.repo or workdir)
    shas = []
    for ref in (args.before, args.after):
        sha = git("rev-parse", "--verify", "--quiet", ref + "^{commit}", cwd=root, check=False)
        if not sha:
            die("commit %s is not in this repository; fetch it first" % ref)
        shas.append(sha)
    if shas[0] == shas[1]:
        die("--before and --after are the same commit")
    changed = [item for item in git("diff", "--name-only", "--no-renames", "-z", *shas, cwd=root).split("\0") if item]
    tree = {item for sha in shas
            for item in git("ls-tree", "-r", "--name-only", "-z", sha, cwd=root).split("\0") if item}
    selected, oracles = [], {}
    for issue in issues:
        if issue["id"] in fixes or (only and issue["id"] not in only):
            continue
        oracle, problems = load_oracle(workdir, issue["id"])
        if problems:
            die("; ".join(problems))
        selected.append(issue)
        oracles[issue["id"]] = oracle
    record = read_json(os.path.join(workdir, RECORD), {"closures": [], "runs": {}})
    path = os.path.join(workdir, WORKTREE)
    os.makedirs(os.path.join(workdir, LOGS), exist_ok=True)
    results = {}
    for sha in shas:
        ready = False
        for issue in selected:
            oracle = oracles[issue["id"]]
            if oracle is None:
                continue
            key = "%s@%s#%s" % (issue["id"], sha, oracle_digest(oracle))
            if key in record["runs"]:
                results[issue["id"], sha] = (record["runs"][key], "")
                continue
            if not ready:
                prepare(root, path, sha)
                ready = True
            print("run %s at %s" % (issue["id"], sha[:12]), flush=True)
            outcome, reason, output = execute(oracle, path, args.runner, args.timeout)
            git("checkout", "--quiet", "--force", "--detach", sha, cwd=path)
            git("clean", "-fdq", cwd=path)
            write_text(os.path.join(workdir, LOGS, "%s-%s.log" % (issue["id"], sha[:12])),
                       "$ %s\n%s\n[%s] %s\n" % (oracle["command"], output, outcome, reason))
            results[issue["id"], sha] = (outcome, reason)
            if outcome != "unknown":
                record["runs"][key] = outcome
    rows = []
    for issue in selected:
        before = results.get((issue["id"], shas[0]), ("-", ""))
        after = results.get((issue["id"], shas[1]), ("-", ""))
        name, reason = classify(issue, oracles[issue["id"]], before, after, touched(issue, changed, tree))
        rows.append({"issue": issue["id"], "status": issue["status"], "before": before[0], "after": after[0],
                     "predicted": predicted(workdir, fixes, issue["id"]), "class": name, "reason": reason,
                     "verdict": None, "evidence": None})
    number = len(record["closures"]) + 1
    record["closures"].append({"id": number, "fix": fixes, "before": shas[0], "after": shas[1],
                               "date": datetime.datetime.now().strftime("%Y-%m-%d %H:%M"), "rows": rows})
    save(workdir, record)
    print("closure %d: %s" % (number, title(record["closures"][-1])))
    for row in rows:
        print("  %-5s %-7s -> %-7s %-10s %s" % (row["issue"], row["before"], row["after"], row["class"], row["reason"]))
    waiting = [row["issue"] for row in rows if pending(row)]
    print("pending: %s" % (", ".join(waiting) or "none"))
    return 0


# --- verdicts --------------------------------------------------------------------------------------

def pending(row):
    return row["class"] in VERDICTS and not row["verdict"]


def title(closure):
    who = "fix of %s" % ", ".join(closure["fix"]) if closure["fix"] else "a push (which change did it is unknown)"
    return "%s, %s..%s" % (who, closure["before"][:12], closure["after"][:12])


def save(workdir, record):
    write_text(os.path.join(workdir, RECORD), json.dumps(record, indent=2, ensure_ascii=False) + "\n")
    out = ["<!-- generated by issue-closure.py from %s; do not edit -->" % RECORD, "", "# Closures", ""]
    for closure in record["closures"]:
        out += ["## %d. %s" % (closure["id"], title(closure)), "", "Run on %s." % closure["date"], "",
                "| Issue | Status then | Before | After | Predicted | Result | Why | Verdict |",
                "| --- | --- | --- | --- | --- | --- | --- | --- |"]
        for row in closure["rows"]:
            verdict = "**pending**" if pending(row) else row["verdict"] or "-"
            if row["evidence"]:
                verdict += ": " + row["evidence"]
            cells = [row["issue"], row["status"], row["before"], row["after"], row["predicted"] or "-",
                     row["class"], row["reason"] or "-", verdict]
            out.append("| " + " | ".join(re.sub(r"\s+", " ", cell).replace("|", "\\|") for cell in cells) + " |")
        out.append("")
    write_text(os.path.join(workdir, REPORT), "\n".join(out))


def cmd_resolve(workdir, args):
    record = read_json(os.path.join(workdir, RECORD), {"closures": [], "runs": {}})
    found = [(closure, row) for closure in record["closures"] for row in closure["rows"]
             if row["issue"] == args.issue and row["class"] in VERDICTS
             and (closure["id"] == args.closure if args.closure else pending(row))]
    if not found:
        die("no %s row for %s" % ("such" if args.closure else "pending", args.issue))
    if len(found) > 1:
        die("%s is pending in closures %s; pass --closure"
            % (args.issue, ", ".join(str(closure["id"]) for closure, _ in found)))
    row = found[0][1]
    if args.verdict not in VERDICTS[row["class"]]:
        die("a %s row takes %s" % (row["class"], " | ".join(VERDICTS[row["class"]])))
    if not args.evidence.strip():
        die("--evidence must say what the code shows")
    row["verdict"], row["evidence"] = args.verdict, args.evidence.strip()
    save(workdir, record)
    print("%s: %s" % (args.issue, args.verdict))
    return 0


def cmd_status(workdir, _args):
    record = read_json(os.path.join(workdir, RECORD), {"closures": [], "runs": {}})
    issues = {issue["id"]: issue for issue in load_issues(workdir)}
    bad, latest = [], {}
    for closure in record["closures"]:
        for ident in closure["fix"]:
            latest.pop(ident, None)
        for row in closure["rows"]:
            if pending(row):
                bad.append("closure %d: %s is pending (%s: %s)" % (closure["id"], row["issue"], row["class"], row["reason"]))
            if row["verdict"]:
                latest[row["issue"]] = (closure["id"], row["verdict"])
    for ident, (number, verdict) in sorted(latest.items()):
        issue = issues.get(ident)
        if issue is None:
            bad.append("closure %d: %s is no longer in the review" % (number, ident))
        elif verdict == "closed" and not (issue["status"] == "Done" and "closed by" in issue["status_text"]):
            bad.append("closure %d: %s was closed, but the review does not say `Done (closed by ...)`" % (number, ident))
        elif verdict in ("open", "hidden", "reopened") and finished(issue):
            bad.append("closure %d: %s is %s in the review, but the verdict is %s" % (number, ident, issue["status"], verdict))
    for line in bad:
        print(line)
    print("closures: %d, %s" % (len(record["closures"]), "%d to settle" % len(bad) if bad else "all settled"))
    return 1 if bad else 0


def cmd_clean(workdir, args):
    path = os.path.join(workdir, WORKTREE)
    if own_worktree(path):
        root = git("rev-parse", "--show-toplevel", cwd=args.repo or workdir)
        git("worktree", "remove", "--force", path, cwd=root)
        print("removed %s" % path)
    else:
        print("nothing to remove")
    return 0


def main(argv):
    parser = argparse.ArgumentParser(description="Find the issues another issue's fix closed, reopened, or left open.")
    parser.add_argument("workdir")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("check")
    sub.add_parser("status")
    run = sub.add_parser("run")
    run.add_argument("--before", required=True)
    run.add_argument("--after", required=True)
    run.add_argument("--fix")
    run.add_argument("--only")
    run.add_argument("--timeout", type=int, default=900)
    run.add_argument("--runner")
    run.add_argument("--repo")
    resolve = sub.add_parser("resolve")
    resolve.add_argument("issue")
    resolve.add_argument("--verdict", required=True)
    resolve.add_argument("--evidence", required=True)
    resolve.add_argument("--closure", type=int)
    clean = sub.add_parser("clean")
    clean.add_argument("--repo")
    args = parser.parse_args(argv)
    workdir = os.path.abspath(args.workdir)
    if not os.path.isdir(workdir):
        die("work directory not found: %s" % workdir)
    return {"check": cmd_check, "run": cmd_run, "resolve": cmd_resolve,
            "status": cmd_status, "clean": cmd_clean}[args.command](workdir, args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

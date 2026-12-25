#!/usr/bin/env python3
"""stored-writers.py: which published builds write a stored record in the old format, and what that
means for a finding that depends on the old value.

The rule is oracle.md §2a. The script collects facts and checks the reasoning. It cannot know where a
build ran or whether its data was kept: a person or a source says that.

    stored-writers.py <workdir> builds [--repo <dir>] [--head <dir|ref>] [--base <ref>]
                                       [--releases owner/name | --no-releases]
        read 02-stored-records.json; list every tag and release that matches `tags`; read each
        record's block in each build; write 02-stored-builds.json and 02-stored-builds.md.
        Exit 1 when the reviewed code itself does not show a field: the search is wrong.
    stored-writers.py <workdir> check [--review <review-file>]
        derive the result of every row of 04-stored-values.json and compare it with the row; write
        04-stored-values.md. Exit 1 with one line per problem. --review also compares the issues of
        the review file (severity, When, build name, decision, manual check).
    stored-writers.py <workdir> answer <check-id> --data kept|not-kept --by "<who>" --source "<what>"
        record the answer to a manual check and list every issue that it closes or re-rates.

02-stored-records.json (Step 2; `"records": []` with a `why` when no stored format changes):

    {"tags": ["app/v*"],                      git tag patterns of the published builds
     "releases": "owner/name",                GitHub repository of the releases, or null
     "records": [{
        "id": "W1", "record": "order row", "store": "table `orders`, shared by all versions",
        "reader": "`pkg::read`",              the code that reads the record
        "reader_versions": "any",             "any", or the version names the reader accepts
        "fields": [{"file": "a/b.go", "block": "type Order struct", "field": "currency"}]}]}
                                              "block": null searches the file;
                                              "match": a regex to use instead of the field name;
                                              "end": a regex for the last line of the block

04-stored-values.json (Step 4a; one row per record and issue, or one row with `"issue": null` and a
`why` for a record with no finding; an Unknown row uses an id such as `Q1`, because it is not an issue):

    [{"record": "W1", "issue": "H1",
      "severity_proposal": "High", "severity": "High", "when": "Live",
      "writers": [
        {"builds": ["app/v1.*"], "version_name": "v1",
         "reads": "yes" | "no",               does the reviewed code read what this build stored?
         "blocked_by": "version name" | "spec rule" | "separate store" | "not kept",   only with "no"
         "why": "...",                        the code or the rule (`R8`) that shows it
         "runs": "production" | "test" | "unclear" | "kept",                  only with "yes"
         "source": "..."}],                   a quote or a link; the reader is not a source
      "rules": [{"rule": "R8", "why": "..."}],        every register rule about this record
      "result": "Shown" | "Build-only" | "Excluded" | "Unknown",
      "decision": "D1",
      "check": {"id": "MC1", "question": "...", "where": "...", "who": "..."},     Build-only, Unknown
      "second": {"agent": "disprove W1", "result": "Shown", "why": "..."},    a High or Critical row
      "person_decides": true}]                        when the second result differs

`builds` holds tags or patterns of 02-stored-builds.json. Two other writers are allowed: `head` (the
reviewed code writes the value itself) and `other:<name>` (a writer that is not a published build).

Needs python3 (3.7+) and git; `gh` for the releases. It reads only: no tag is fetched, and the
checkout is never edited.
"""

import argparse
import datetime
import fnmatch
import json
import os
import re
import subprocess
import sys

RECORDS, BUILDS = "02-stored-records.json", "02-stored-builds.json"
VALUES = "04-stored-values.json"
RESULTS = ("Shown", "Build-only", "Excluded", "Unknown")
SEVERITIES = ("Low", "Medium", "High", "Critical")
BLOCKS = ("version name", "spec rule", "separate store", "not kept")
RUNS = ("production", "test", "unclear", "kept")
# A line of the release notes that limits the build. It is quoted, never interpreted further.
LIMIT = re.compile(r"test-?net|test build|not for (?:main|prod)|staging|do not (?:deploy|use)", re.I)
# app/v1.2.3 or app/v1.2: anything after the numbers is a suffix (rc, shadow, beta).
PLAIN = re.compile(r"(?:^|/)v?\d+(?:\.\d+)*$")


def die(message):
    sys.stderr.write("stored-writers: %s\n" % message)
    sys.exit(2)


def load(workdir, name):
    path = os.path.join(workdir, name)
    try:
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except FileNotFoundError:
        die("%s is missing" % path)
    except ValueError as exc:
        die("%s is not valid JSON: %s" % (path, exc))


def save(workdir, name, data):
    with open(os.path.join(workdir, name), "w", encoding="utf-8") as handle:
        if name.endswith(".json"):
            json.dump(data, handle, indent=2, ensure_ascii=False)
            handle.write("\n")
        else:
            handle.write(data)


def run(args, cwd=None):
    """stdout, or None when the command failed."""
    try:
        done = subprocess.run(args, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except FileNotFoundError:
        die("%s is not installed" % args[0])
    return done.stdout.decode("utf-8", "replace") if done.returncode == 0 else None


# ---- builds ------------------------------------------------------------------------------------

def writes(text, spec):
    """yes | no | no file | no block: does this version of the file have the field?"""
    if text is None:
        return "no file"
    lines = text.splitlines()
    if spec.get("block"):
        start = next((i for i, line in enumerate(lines) if spec["block"] in line), None)
        if start is None:
            return "no block"
        indent = len(lines[start]) - len(lines[start].lstrip())
        end = re.compile(spec.get("end") or r"^\s{0,%d}[})\]]" % indent)
        body = []
        for line in lines[start + 1:]:
            if end.search(line):
                break
            body.append(line)
        lines = [lines[start]] + body
    code = "\n".join(re.sub(r"(?:^|\s)(?://|#|--).*$", "", line) for line in lines)
    pattern = spec.get("match") or r"(?<!\w)%s(?!\w)" % re.escape(spec["field"])
    return "yes" if re.search(pattern, code) else "no"


def read_at(repo, ref, path):
    return run(["git", "show", "%s:%s" % (ref, path)], cwd=repo)


def cmd_builds(args):
    config = load(args.workdir, RECORDS)
    if not config.get("records"):
        if not config.get("why"):
            die("%s has no records and no `why`" % RECORDS)
        save(args.workdir, BUILDS, {"builds": [], "why": config["why"]})
        save(args.workdir, "02-stored-builds.md", "# Published builds\n\nNo stored format changes: %s\n" % config["why"])
        print("builds: no stored format changes")
        return 0
    if not config.get("tags"):
        die("%s needs `tags`" % RECORDS)
    head = args.head or os.path.join(args.workdir, "change-wt")
    head_is_dir = os.path.isdir(head)

    def at_head(path):
        if not head_is_dir:
            return read_at(args.repo, head, path)
        full = os.path.join(head, path)
        if not os.path.isfile(full):
            return None
        with open(full, encoding="utf-8", errors="replace") as handle:
            return handle.read()

    failed = []
    for record in config["records"]:
        for spec in record["fields"]:
            found = writes(at_head(spec["file"]), spec)
            if found != "yes":
                failed.append("%s: the reviewed code does not show `%s` in %s (%s)" % (
                    record["id"], spec["field"], spec["file"], found))
            if args.base and writes(read_at(args.repo, args.base, spec["file"]), spec) == "yes":
                failed.append("%s: the base already has `%s` in %s, so the search matches something else" % (
                    record["id"], spec["field"], spec["file"]))
    if failed:
        print("\n".join(failed))
        print("builds: the search is wrong; correct %s" % RECORDS)
        return 1

    tags = {}
    for pattern in config["tags"]:
        for tag in (run(["git", "tag", "-l", pattern], cwd=args.repo) or "").split():
            tags[tag] = {"tag": tag, "local": True, "release": None}
    source = None if args.no_releases else (args.releases or config.get("releases"))
    if source:
        listed = run(["gh", "release", "list", "-R", source, "-L", "1000",
                      "--json", "tagName,publishedAt,isDraft"])
        if listed is None:
            die("cannot list the releases of %s; sign in to gh, or pass --no-releases" % source)
        for item in json.loads(listed):
            tag = item["tagName"]
            if item["isDraft"] or not any(fnmatch.fnmatchcase(tag, p) for p in config["tags"]):
                continue
            build = tags.setdefault(tag, {"tag": tag, "local": False})
            view = run(["gh", "release", "view", tag, "-R", source, "--json", "body,url"])
            if view is None:
                die("cannot read the release %s" % tag)
            view = json.loads(view)
            build["release"] = {"date": (item["publishedAt"] or "")[:10], "url": view["url"],
                                "notes": view["body"] or ""}
    if not tags:
        die("no tag or release matches %s" % ", ".join(config["tags"]))

    for build in tags.values():
        notes = (build["release"] or {}).get("notes", "")
        build["limit"] = next((line.strip()[:300] for line in notes.splitlines() if LIMIT.search(line)), None)
        build["suffix"] = not PLAIN.search(build["tag"])
        build["records"] = {}
        for record in config["records"]:
            states = []
            for spec in record["fields"]:
                if build["local"]:
                    text = read_at(args.repo, "refs/tags/%s" % build["tag"], spec["file"])
                else:
                    text = run(["gh", "api", "-H", "Accept: application/vnd.github.raw",
                                "repos/%s/contents/%s?ref=%s" % (source, spec["file"], build["tag"])])
                states.append(writes(text, spec))
            odd = [s for s in states if s in ("no file", "no block")]
            build["records"][record["id"]] = (
                "new" if all(s == "yes" for s in states) else
                "read by hand (%s)" % ", ".join(sorted(set(odd))) if odd else "old")
    builds = sorted(tags.values(), key=lambda b: ((b["release"] or {}).get("date", ""), b["tag"]), reverse=True)
    save(args.workdir, BUILDS, {"collected": datetime.datetime.now().strftime("%Y-%m-%d %H:%M"),
                                "releases": source, "builds": builds})
    ids = [record["id"] for record in config["records"]]
    out = ["# Published builds", "",
           "Generated by `stored-writers.py builds`. `old`: the build stores the record without the new "
           "field. The notes are quoted; they do not say where a build ran.", ""]
    out += ["- **%s** %s: %s. Reader %s accepts: %s." % (
        r["id"], r["record"], r["store"], r["reader"],
        r["reader_versions"] if isinstance(r["reader_versions"], str) else ", ".join(r["reader_versions"]))
        for r in config["records"]]
    out += ["", "| build | released | %s | limit in its notes | tag suffix |" % " | ".join(ids),
            "| --- | --- | %s | --- | --- |" % " | ".join("---" for _ in ids)]
    for build in builds:
        out.append("| `%s` | %s | %s | %s | %s |" % (
            build["tag"], (build["release"] or {}).get("date") or "tag only",
            " | ".join(build["records"][i] for i in ids),
            ('"%s"' % build["limit"].replace("|", "\\|")) if build["limit"] else "—",
            "yes" if build["suffix"] else "—"))
    save(args.workdir, "02-stored-builds.md", "\n".join(out) + "\n")
    print("builds: %d published, %s" % (len(builds), ", ".join(
        "%s old in %d" % (i, sum(b["records"][i] != "new" for b in builds)) for i in ids)))
    if not source:
        print("builds: the releases were not read, so no build has notes")
    return 0


# ---- check -------------------------------------------------------------------------------------

def derive(writers):
    """The fixed order of oracle.md §2a."""
    readable = [w for w in writers if w.get("reads") == "yes"]
    runs = {w.get("runs") for w in readable}
    if not readable:
        return "Excluded"
    if runs & {"production", "kept"}:
        return "Shown"
    return "Build-only" if "test" in runs else "Unknown"


def check_row(row, record, builds, say):
    todo = {b["tag"]: b for b in builds if b["records"].get(record["id"]) != "new"}
    seen = {}
    for writer in row.get("writers") or []:
        names = writer.get("builds") or []
        label = ", ".join(names) or "a writer"
        special = [n for n in names if n == "head" or n.startswith("other:")]
        matched = []
        for name in names:
            if name in special:
                continue
            hits = [t for t in todo if fnmatch.fnmatchcase(t, name)]
            if not hits:
                say("%s matches no build that stores the old format" % name)
            matched += hits
        for tag in matched:
            if tag in seen:
                say("%s is in two writer rows" % tag)
            seen[tag] = writer
        if not writer.get("why"):
            say("%s has no `why`" % label)
        if matched and not writer.get("version_name"):
            say("%s has no `version_name`: read it in the build or its notes" % label)
        if writer.get("reads") == "no":
            blocked = writer.get("blocked_by")
            if blocked not in BLOCKS:
                say("%s: `blocked_by` must be one of: %s" % (label, ", ".join(BLOCKS)))
            accepts = record.get("reader_versions")
            if blocked == "version name" and (accepts == "any" or writer.get("version_name") in (accepts or [])):
                say("%s has the version name %s, which the reader accepts, so the name does not block it" % (
                    label, writer.get("version_name")))
            if blocked == "spec rule" and not re.search(r"\bR\d+\b", writer.get("why") or ""):
                say("%s is blocked by a rule, but `why` names no rule id" % label)
        elif writer.get("reads") == "yes":
            runs = writer.get("runs")
            if runs not in RUNS:
                say("%s: `runs` must be one of: %s" % (label, ", ".join(RUNS)))
            if not writer.get("source"):
                say("%s has no `source` for where it ran" % label)
            if runs == "production":
                for tag in matched:
                    build = todo[tag]
                    if build["limit"]:
                        say('%s is not a production build: its notes say "%s"' % (tag, build["limit"]))
                    elif (build["suffix"] or not build["release"]) and not writer.get("deployed"):
                        say("%s has a tag suffix or no release: put the deployment record in `deployed`, "
                            "or use `unclear`" % tag)
        else:
            say("%s: `reads` must be yes or no" % label)
    missing = sorted(set(todo) - set(seen))
    if missing:
        say("no writer row for: %s" % ", ".join(missing))
    if not row.get("rules") and not row.get("rules_none"):
        say("lists no register rule about this record (or `rules_none` with the reason)")
    for rule in row.get("rules") or []:
        if not rule.get("rule") or not rule.get("why"):
            say("a rule row needs `rule` and `why`")

    result = derive(row.get("writers") or [])
    if row.get("result") != result:
        say("says %s, but its writers give %s" % (row.get("result"), result))
    for key in ("severity_proposal", "severity"):
        if row.get(key) not in SEVERITIES:
            say("`%s` must be one of: %s" % (key, ", ".join(SEVERITIES)))
    high = SEVERITIES[2:]
    if result in ("Build-only", "Unknown"):
        check = row.get("check") or {}
        if not all(check.get(k) for k in ("id", "question", "where", "who")):
            say("%s needs a `check` with id, question, where and who" % result)
    if result == "Build-only":
        if row.get("severity") in high:
            say("is Build-only and rated %s: rate it for the deployments that build ran on" % row["severity"])
        if not (row.get("when") or "").startswith("Latent"):
            say("is Build-only, so `when` must be `Latent (only data stored by <build>)`")
        if not row.get("decision"):
            say("is Build-only and has no decision for a person")
    answered = (row.get("check") or {}).get("answer")
    if (row.get("severity_proposal") in high or row.get("severity") in high) and not answered:
        second = row.get("second") or {}
        if second.get("result") not in RESULTS or not second.get("agent") or not second.get("why"):
            say("was proposed as High or Critical and has no second opinion")
        elif second["result"] != result and not row.get("person_decides"):
            say("the second opinion is %s, not %s: set `person_decides` and leave the decision open" % (
                second["result"], result))
    return result


def check_review(path, rows, say):
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import review_issues
    try:
        issues = {issue["id"]: issue for issue in review_issues.parse(path)}
    except (OSError, review_issues.ReviewError) as exc:
        die(str(exc))
    known = {row["issue"] for row in rows if row.get("issue")}
    for ident, issue in issues.items():
        reach = review_issues.field(issue["text"].splitlines(), "Reach")
        if "§2a" in reach and ident not in known:
            say("%s: its Reach uses §2a, but %s has no row for it" % (ident, VALUES))
    for row in rows:
        ident = row.get("issue")
        if not ident or row.get("result") == "Unknown":
            if ident in issues:
                say("%s: an Unknown value is a question for the author, not an issue" % ident)
            continue
        issue = issues.get(ident)
        if not issue:
            say("%s: is not in the review" % ident)
            continue
        if issue["severity"] != row.get("severity"):
            say("%s: the review says %s, the row says %s" % (ident, issue["severity"], row.get("severity")))
        if row["result"] == "Excluded" and issue["status"] != "Overstated":
            say("%s: is Excluded, so its status must be Overstated" % ident)
        if row["result"] != "Build-only":
            continue
        if issue["status"] != "Open":
            say("%s: waits for a manual check, so its status must be Open" % ident)
        if row.get("decision") not in issue["decisions"]:
            say("%s: the review does not link the decision %s" % (ident, row.get("decision")))
        tests = [n for w in row["writers"] if w.get("runs") == "test" for n in w["builds"]]
        for name in tests:
            short = name.split("/")[-1].rstrip("*")
            if short not in issue["title"]:
                say("%s: the title does not name the build %s" % (ident, short))
        first = review_issues.first_step(issue["fix"])
        if "manual check" not in first.lower():
            say("%s: the first step of Fix must be the manual check" % ident)


def cmd_check(args):
    config, rows = load(args.workdir, RECORDS), None
    found = []
    if not config.get("records"):
        if not config.get("why"):
            die("%s has no records and no `why`" % RECORDS)
        rows = []
    else:
        builds, rows = load(args.workdir, BUILDS)["builds"], load(args.workdir, VALUES)
        records = {r["id"]: r for r in config["records"]}
        for ident in sorted(set(records) - {row.get("record") for row in rows}):
            found.append("%s: has no row in %s" % (ident, VALUES))
        for row in rows:
            name = "%s/%s" % (row.get("record"), row.get("issue") or "no finding")
            if row.get("record") not in records:
                found.append("%s: unknown record" % name)
            elif not row.get("issue"):
                if not row.get("why"):
                    found.append("%s: needs a `why`" % name)
            else:
                check_row(row, records[row["record"]], builds, lambda m, n=name: found.append("%s: %s" % (n, m)))
        ids = {}
        for row in rows:
            check = row.get("check") or {}
            if check.get("id") and ids.setdefault(check["id"], check.get("question")) != check.get("question"):
                found.append("%s: is used for two different questions" % check["id"])
    if args.review:
        check_review(args.review, rows, found.append)
    for line in found:
        print(line)
    if not found:
        save(args.workdir, "04-stored-values.md", render(config, rows))
    print("stored values: %s" % ("%d problem(s)" % len(found) if found else "ok, %d row(s)" % len(rows)))
    return 1 if found else 0


def render(config, rows):
    out = ["# Stored values", "", "Generated by `stored-writers.py check`.", ""]
    if not config.get("records"):
        return "\n".join(out + ["No stored format changes: %s" % config["why"], ""])
    names = {r["id"]: r["record"] for r in config["records"]}
    out += ["| record | issue | writers the reviewed code reads | result | second opinion | severity |",
            "| --- | --- | --- | --- | --- | --- |"]
    for row in rows:
        if not row.get("issue"):
            out.append("| %s %s | — | %s | no finding | — | — |" % (row["record"], names[row["record"]], row["why"]))
            continue
        readable = "; ".join("%s (%s)" % (", ".join("`%s`" % n for n in w["builds"]), w["runs"])
                             for w in row["writers"] if w["reads"] == "yes") or "none"
        out.append("| %s %s | %s | %s | %s | %s | %s |" % (
            row["record"], names[row["record"]], row["issue"], readable, row["result"],
            (row.get("second") or {}).get("result", "—"), row["severity"]))
    checks = {}
    for row in rows:
        if (row.get("check") or {}).get("id"):
            checks.setdefault(row["check"]["id"], (row["check"], []))[1].append(row["issue"])
    if checks:
        out += ["", "## Manual checks", "", "| check | question | where to look | who can answer | waits for it | answer |",
                "| --- | --- | --- | --- | --- | --- |"]
        for ident, (check, issues) in sorted(checks.items()):
            answer = check.get("answer")
            out.append("| %s | %s | %s | %s | %s | %s |" % (
                ident, check["question"], check["where"], check["who"], ", ".join(issues),
                "%s, %s (%s)" % (answer["data"], answer["by"], answer["date"]) if answer else "open"))
    return "\n".join(out) + "\n"


# ---- answer ------------------------------------------------------------------------------------

def cmd_answer(args):
    config, rows = load(args.workdir, RECORDS), load(args.workdir, VALUES)
    hit = [row for row in rows if (row.get("check") or {}).get("id") == args.check]
    if not hit:
        die("no row waits for %s" % args.check)
    today = datetime.date.today().isoformat()
    for row in hit:
        row["check"]["answer"] = {"data": args.data, "by": args.by, "source": args.source, "date": today}
        for writer in row["writers"]:
            if writer.get("reads") == "yes" and writer.get("runs") in ("test", "unclear"):
                if args.data == "kept":
                    writer["runs"] = "kept"
                else:
                    writer.update(reads="no", blocked_by="not kept")
                    writer.pop("runs", None)
                    writer["why"] = "no data of this build is kept (%s)" % args.source
                writer["source"] = args.source
        row["result"] = derive(row["writers"])
        if args.data == "kept":
            print("%s: now %s. Rate the severity and When again, and write its decision again (%s)." % (
                row["issue"], row["result"], row.get("decision") or "none yet"))
        else:
            print("%s: now %s. Mark it Overstated (%s, %s) and close %s." % (
                row["issue"], row["result"], args.check, today, row.get("decision") or "no decision"))
    save(args.workdir, VALUES, rows)
    save(args.workdir, "04-stored-values.md", render(config, rows))
    print("then run: stored-writers.py %s check --review <review-file>" % args.workdir)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("workdir")
    commands = parser.add_subparsers(dest="command", required=True)
    sub = commands.add_parser("builds")
    sub.add_argument("--repo", default=".", help="the git repository that holds the tags (default: here)")
    sub.add_argument("--head", help="the reviewed code: a directory or a ref of --repo (default: <workdir>/change-wt)")
    sub.add_argument("--base", help="a ref of --repo without the change; its old format is checked too")
    sub.add_argument("--releases", help="owner/name; overrides `releases` in the file")
    sub.add_argument("--no-releases", action="store_true")
    sub = commands.add_parser("check")
    sub.add_argument("--review")
    sub = commands.add_parser("answer")
    sub.add_argument("check")
    sub.add_argument("--data", choices=("kept", "not-kept"), required=True)
    sub.add_argument("--by", required=True)
    sub.add_argument("--source", required=True)
    args = parser.parse_args()
    if not os.path.isdir(args.workdir):
        die("%s is not a directory" % args.workdir)
    return {"builds": cmd_builds, "check": cmd_check, "answer": cmd_answer}[args.command](args)


if __name__ == "__main__":
    sys.exit(main())

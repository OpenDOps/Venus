#!/usr/bin/env python3
"""spec-worktree.py: the spec worktree — where proposed specification changes live until approved and applied.

    spec-worktree.py <workdir> create
        cut <workdir>/spec-wt on a new branch: `spec/pr-<n>` from the PR head in `pr` mode, else `spec/<branch>`
        from HEAD with the uncommitted documents as a baseline commit. Starts the ledger 06-spec-changes.md.
    spec-worktree.py <workdir> add --id SD1 --from V3 --file <path>... [--section <s>] --relation <rel>
                         --basis <stated|inferred> [--auto yes|no] [--depends SD2] [--message <text>] [--amend]
        commit one change already edited in the worktree (its files only) and record it: status Open.
        --auto defaults to yes iff basis is stated and the relation is additive (adds, strengthens, stale).
    spec-worktree.py <workdir> approve SD1,SD3 | --clean [--by <who>]
        approve rows. --clean approves what --auto-approve-specs would: auto-approvable, stated, additive.
    spec-worktree.py <workdir> reject SD2 [--by <who>] [--reason <text>]
    spec-worktree.py <workdir> build [--partial]
        rebuild a clean branch <branch>-approved from the approved commits in ledger order and write
        01-spec-approved.patch. Refuses while a row is Open unless --partial; stops when an approved row
        depends on a rejected one.
    spec-worktree.py <workdir> apply --to checkout|branch [--dry-run]
        land the approved changes where the change's branch is checked out: --to checkout applies the patch and
        leaves it uncommitted; --to branch cherry-picks the commits. Refuses when the PR moved, when the
        change's branch is not checked out, or when the patch does not apply cleanly. Never pushes.
    spec-worktree.py <workdir> status
    spec-worktree.py <workdir> remove [--delete-branch]

Ledger 06-spec-changes.md, one row per change:
    | id | from | file | section | relation | basis | auto-approvable | status | commit | depends | decided |
Status: Open · Approved · Approved (auto) · Rejected · Applied. SD ids stay in the ledger, the specification
report and the review — never in a document or a commit message. Needs python3 (3.7+), git, and `gh` for
`apply` in `pr` mode (to tell whether the PR moved). The checkout is never edited by anything but `apply`.
"""

import argparse
import datetime
import json
import os
import re
import subprocess
import sys

LEDGER = "06-spec-changes.md"
COLUMNS = ("id", "from", "file", "section", "relation", "basis", "auto-approvable", "status", "commit", "depends", "decided")
STATUSES = ("Open", "Approved", "Approved (auto)", "Rejected", "Applied")
OPEN, DONE = ("Open", "Approved", "Approved (auto)"), ("Rejected", "Applied")
# A1 — only adds: an edit that rewrites a rule (`amends`) or contradicts one is never auto-approvable.
ADDITIVE = ("adds", "strengthens", "stale")
HEADER = """<!--
step:    1g / 7
role:    parent
status:  complete
date:    %s
inputs:  01-spec-matrix.md, 01-spec-findings.md, 05-decisions.md
-->

# Spec changes

Every proposed edit of the documents is one commit in `spec-wt/` and one row here. A row is `Open` until a person
approves it, or `--auto-approve-specs` does for what it may; only `spec-worktree.py apply` marks it `Applied`.
Ids stay in this file, the specification report and the review — never in a document or a commit message.

| id | from | file | section | relation | basis | auto-approvable | status | commit | depends | decided |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
"""


def die(message, code=1):
    sys.stderr.write("spec-worktree: %s\n" % message)
    sys.exit(code)


def now():
    return datetime.datetime.now().strftime("%Y-%m-%d %H:%M")


def run(cmd, cwd=None, check=True, ok=(0,)):
    result = subprocess.run(cmd, cwd=cwd, capture_output=True)
    if check and result.returncode not in ok:
        die("%s failed:\n%s" % (" ".join(cmd[:6]), result.stderr.decode(errors="replace").strip()))
    return result


def git(*args, cwd=None, check=True, ok=(0,)):
    return run(["git"] + list(args), cwd=cwd, check=check, ok=ok).stdout


def cell(text):
    return str(text).replace("|", "\\|").replace("\n", " ").strip() or "—"


def uncell(text):
    return text.replace("\\|", "|").strip()


class Work:
    """The work directory: its change state, its spec worktree state and its ledger."""

    def __init__(self, workdir):
        self.workdir = os.path.abspath(workdir)
        self.wt = os.path.join(self.workdir, "spec-wt")
        self.state_path = os.path.join(self.workdir, "spec-wt.state.json")
        self.ledger_path = os.path.join(self.workdir, LEDGER)
        self.state = {}
        self.rows = []

    def load_change(self):
        path = os.path.join(self.workdir, "change", "state.json")
        if os.path.exists(path):
            with open(path, encoding="utf-8") as handle:
                return json.load(handle)
        return None

    def load(self, need_wt=True):
        if not os.path.exists(self.state_path):
            die("no spec worktree in %s; run `create` first" % self.workdir, 2)
        with open(self.state_path, encoding="utf-8") as handle:
            self.state = json.load(handle)
        if need_wt and not os.path.isdir(self.wt):
            die("spec-wt is gone; run `remove --delete-branch` then `create`, and `build` from the ledger" % self.workdir, 2)
        self.rows = self.read_ledger()
        return self

    # ---- the ledger

    def read_ledger(self):
        rows = []
        if not os.path.exists(self.ledger_path):
            return rows
        with open(self.ledger_path, encoding="utf-8") as handle:
            for line in handle:
                if not line.startswith("| SD"):
                    continue
                cells = [uncell(c) for c in re.split(r"(?<!\\)\|", line.strip())[1:-1]]
                row = dict(zip(COLUMNS, cells + ["—"] * (len(COLUMNS) - len(cells))))
                rows.append(row)
        return rows

    def write_ledger(self):
        out = [HEADER % now()]
        for r in self.rows:
            out.append("| " + " | ".join(cell(r.get(c, "—")) for c in COLUMNS) + " |\n")
        with open(self.ledger_path, "w", encoding="utf-8") as handle:
            handle.write("".join(out))

    def row(self, sd):
        for r in self.rows:
            if r["id"] == sd:
                return r
        die("%s is not in %s" % (sd, LEDGER), 2)

    # ---- git in the worktree

    def wt_git(self, *args, **kw):
        return git(*args, cwd=self.wt, **kw)


def cmd_create(work, _args):
    if os.path.isdir(work.wt):
        die("spec-wt already exists in %s: `status`, or `remove` first" % work.workdir, 2)
    change = work.load_change()
    mode = change["mode"] if change else "docs"
    if mode == "pr":
        repo_dir, base, branch = change["repo_dir"], change["head"], "spec/pr-%d" % change["number"]
    else:
        repo_dir = change["repo_dir"] if change else git("rev-parse", "--show-toplevel").decode().strip()
        head_ref = change["head_ref"] if change else git("rev-parse", "--abbrev-ref", "HEAD", cwd=repo_dir).decode().strip()
        base, branch = "HEAD", "spec/%s" % (head_ref.replace("/", "-") or "work")
    os.makedirs(work.workdir, exist_ok=True)
    exists = run(["git", "rev-parse", "--verify", "--quiet", branch], cwd=repo_dir, check=False).returncode == 0
    if exists:
        git("worktree", "add", work.wt, branch, cwd=repo_dir)
    else:
        git("worktree", "add", "-b", branch, work.wt, base, cwd=repo_dir)
    baseline = 0
    if mode != "pr":
        # The uncommitted documents of the checkout are the state the audit read: make them the baseline.
        status = git("status", "--porcelain", "-z", "--untracked-files=all", cwd=repo_dir).decode("utf-8", "replace")
        for entry in [e for e in status.split("\0") if e.strip()]:
            code, path = entry[:2], entry[3:]
            if not path.lower().endswith((".md", ".mdx", ".rst", ".adoc")):
                continue
            full = os.path.join(repo_dir, path)
            target = os.path.join(work.wt, path)
            if code.strip() == "D" or not os.path.isfile(full):
                if os.path.exists(target):
                    os.remove(target)
                    baseline += 1
                continue
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with open(full, "rb") as src, open(target, "wb") as dst:
                dst.write(src.read())
            baseline += 1
        if baseline:
            work.wt_git("add", "-A")
            work.wt_git("commit", "--quiet", "-m", "spec: baseline — the uncommitted documents of the checkout")
    work.state = {"mode": mode, "branch": branch, "base": work.wt_git("rev-parse", "HEAD").decode().strip(),
                  "cut_from": base, "repo_dir": repo_dir, "worktree": work.wt, "baseline_files": baseline,
                  "approved_branch": None, "created": now(), "private": bool(change and change.get("private"))}
    with open(work.state_path, "w", encoding="utf-8") as handle:
        json.dump(work.state, handle, indent=2)
        handle.write("\n")
    work.rows = work.read_ledger()
    work.write_ledger()
    print("spec-wt: branch %s at %s%s; ledger %s" % (branch, work.state["base"][:12], " with %d baseline file(s)" % baseline if baseline else "", LEDGER))
    return 0


def cmd_add(work, args):
    work.load()
    if not args.id or not args.files or not args.relation or not args.basis:
        die("add needs --id, --from, --file, --relation and --basis", 2)
    existing = next((r for r in work.rows if r["id"] == args.id), None)
    if existing and not args.amend:
        die("%s exists; edit the file in spec-wt and pass --amend, or use a new id" % args.id, 2)
    auto = args.auto or ("yes" if args.basis == "stated" and args.relation in ADDITIVE else "no")
    files = [f.rstrip("/") for f in args.files]
    work.wt_git("add", "--", *files)
    if run(["git", "diff", "--cached", "--quiet"], cwd=work.wt, check=False).returncode == 0:
        die("nothing staged for %s: edit the file(s) in %s first" % (args.id, work.wt), 2)
    staged = work.wt_git("diff", "--cached", "--name-only").decode().split()
    message = args.message or ("spec: " + (args.section or files[0]))
    if re.search(r"\b(SD|V|K|F|R)\d+\b", message):
        die("the commit message carries an id (%s); ids stay in the ledger" % message, 2)
    cmd = ["commit", "--quiet", "-m", message] + (["--amend"] if args.amend and existing else [])
    work.wt_git(*cmd)
    sha = work.wt_git("rev-parse", "--short", "HEAD").decode().strip()
    row = {"id": args.id, "from": args.src or "—", "file": ", ".join(staged), "section": args.section or "—",
           "relation": args.relation, "basis": args.basis, "auto-approvable": auto, "status": "Open",
           "commit": sha, "depends": args.depends or "—", "decided": "—"}
    if existing:
        existing.update(row)
    else:
        work.rows.append(row)
    work.write_ledger()
    print("%s: %s committed as %s (%d file(s)); status Open; auto-approvable %s" % (args.id, args.relation, sha, len(staged), auto))
    return 0


def decide(work, ids, status, by, reason=None):
    who = by or os.environ.get("USER") or "someone"
    for sd in ids:
        r = work.row(sd)
        if r["status"] in DONE:
            print("%s stays %s" % (sd, r["status"]))
            continue
        r["status"] = status
        r["decided"] = "%s by %s%s" % (now(), who, " — " + reason if reason else "")
        print("%s: %s" % (sd, status))
    work.write_ledger()


def cmd_approve(work, args):
    work.load()
    if args.clean:
        ids = [r["id"] for r in work.rows if r["status"] == "Open" and r["auto-approvable"].lower() == "yes"
               and r["basis"] == "stated" and r["relation"] in ADDITIVE]
        decide(work, ids, "Approved (auto)", args.by or "--auto-approve-specs")
        print("--clean approved %d row(s); the others stay Open" % len(ids))
    elif args.ids:
        decide(work, [s.strip() for s in args.ids.split(",") if s.strip()], "Approved", args.by)
    else:
        die("approve needs ids or --clean", 2)
    return 0


def cmd_reject(work, args):
    work.load()
    if not args.ids:
        die("reject needs ids", 2)
    decide(work, [s.strip() for s in args.ids.split(",") if s.strip()], "Rejected", args.by, args.reason)
    return 0


def cmd_build(work, args):
    work.load()
    approved = [r for r in work.rows if r["status"] in ("Approved", "Approved (auto)", "Applied")]
    open_rows = [r for r in work.rows if r["status"] == "Open"]
    if open_rows and not args.partial:
        die("Open rows wait for a decision: %s (or --partial to build without them)" % ", ".join(r["id"] for r in open_rows), 2)
    rejected = {r["id"] for r in work.rows if r["status"] == "Rejected"}
    for r in approved:
        deps = [d.strip() for d in r["depends"].split(",") if d.strip() and d.strip() != "—"]
        blocked = [d for d in deps if d in rejected]
        if blocked:
            die("%s is approved but depends on rejected %s: reject it too, or restore the dependency" % (r["id"], ", ".join(blocked)), 2)
    branch = work.state["branch"] + "-approved"
    build_wt = os.path.join(work.workdir, "spec-build")
    repo_dir = work.state["repo_dir"]
    if os.path.isdir(build_wt):
        git("worktree", "remove", "--force", build_wt, cwd=repo_dir, check=False)
    run(["git", "branch", "-D", branch], cwd=repo_dir, check=False)
    git("worktree", "add", "--quiet", "-b", branch, build_wt, work.state["base"], cwd=repo_dir)
    for r in approved:
        if run(["git", "cherry-pick", "--quiet", "--allow-empty", r["commit"]], cwd=build_wt, check=False).returncode != 0:
            # The edit does not stand on its own: it was written over a change that is not approved.
            run(["git", "cherry-pick", "--abort"], cwd=build_wt, check=False)
            git("worktree", "remove", "--force", build_wt, cwd=repo_dir, check=False)
            run(["git", "branch", "-D", branch], cwd=repo_dir, check=False)
            files = {f.strip() for f in r["file"].split(",")}
            others = [o["id"] + " (" + o["status"] + ")" for o in work.rows if o["id"] != r["id"]
                      and o["status"] not in ("Approved", "Approved (auto)", "Applied") and files & {f.strip() for f in o["file"].split(",")}]
            die("%s (%s) does not apply cleanly on the approved set: it was written over a change that is not "
                "approved%s. Approve them together, or edit %s in spec-wt so the change stands on its own, and "
                "`add --amend`." % (r["id"], r["relation"], " — " + ", ".join(others) if others else "",
                                   ", ".join(sorted(files))), 2)
    patch = git("diff", work.state["base"], branch, cwd=repo_dir)
    git("worktree", "remove", "--force", build_wt, cwd=repo_dir)
    with open(os.path.join(work.workdir, "01-spec-approved.patch"), "wb") as handle:
        handle.write(patch)
    work.state["approved_branch"] = branch
    work.state["approved_commits"] = [r["commit"] for r in approved]
    with open(work.state_path, "w", encoding="utf-8") as handle:
        json.dump(work.state, handle, indent=2)
        handle.write("\n")
    print("%s: %d approved change(s) in ledger order; 01-spec-approved.patch %d bytes%s" % (
        branch, len(approved), len(patch), "; %d Open left out (--partial)" % len(open_rows) if open_rows else ""))
    return 0


def pr_moved(work, change):
    if not change or change.get("mode") != "pr":
        return False
    result = run(["gh", "api", "repos/%s/pulls/%d" % (change["repo"], change["number"])], check=False)
    if result.returncode != 0:
        die("cannot tell whether the PR moved (gh failed); pass --force to apply anyway", 2)
    return json.loads(result.stdout)["head"]["sha"] != change["head"]


def cmd_apply(work, args):
    work.load(need_wt=False)
    change = work.load_change()
    patch = os.path.join(work.workdir, "01-spec-approved.patch")
    if not os.path.exists(patch):
        die("no 01-spec-approved.patch; run `build` first", 2)
    if pr_moved(work, change) and not args.force:
        die("the PR moved since it was pinned; collect it again and re-audit before applying", 2)
    checkout = git("rev-parse", "--show-toplevel").decode().strip()
    branch = (change or {}).get("head_ref")
    current = git("rev-parse", "--abbrev-ref", "HEAD", cwd=checkout).decode().strip()
    if branch and current != branch:
        die("the change's branch `%s` is not checked out (this is `%s`); check it out first" % (branch, current), 2)
    if change and change.get("private"):
        print("note: this change is private (an unpublished advisory or a private fork); nothing is pushed, keep it so")
    if run(["git", "apply", "--check", patch], cwd=checkout, check=False).returncode != 0:
        die("01-spec-approved.patch does not apply cleanly to %s (`git apply --check` failed)" % checkout, 2)
    approved = [r for r in work.rows if r["status"] in ("Approved", "Approved (auto)")]
    if args.dry_run:
        print("dry run: the patch applies to %s; %d change(s) would land" % (checkout, len(approved)))
        return 0
    if args.to == "checkout":
        run(["git", "apply", patch], cwd=checkout)
    else:
        for r in approved:
            git("cherry-pick", "--quiet", "--allow-empty", r["commit"], cwd=checkout)
    # After apply: anchors of every changed document, then the rows are Applied.
    files = sorted({f.strip() for r in approved for f in r["file"].split(",")})
    checker = os.path.join(os.path.dirname(os.path.abspath(__file__)), "merge-review.py")
    for path in files:
        full = os.path.join(checkout, path)
        if not os.path.isfile(full) or not path.endswith(".md"):
            continue
        result = run(["python3", checker, "--check", full], check=False)
        print("  anchors %s: %s" % (path, "ok" if result.returncode == 0 else "BROKEN — fix the links"))
    for r in approved:
        r["status"] = "Applied"
        r["decided"] = (r["decided"] + "; " if r["decided"] not in ("", "—") else "") + "applied %s" % now()
    work.write_ledger()
    print("applied %d change(s) to %s (%s); rows marked Applied; check stale restatements of the edited rules" % (
        len(approved), checkout, "uncommitted" if args.to == "checkout" else "cherry-picked onto %s" % current))
    return 0


def cmd_status(work, _args):
    work.load(need_wt=False)
    change = work.load_change()
    print("spec-wt: branch %s (base %s)%s" % (work.state["branch"], work.state["base"][:12],
          ", approved branch " + work.state["approved_branch"] if work.state.get("approved_branch") else ""))
    if not work.rows:
        print("no spec changes recorded")
    for status in STATUSES:
        ids = [r["id"] for r in work.rows if r["status"] == status]
        if ids:
            print("  %-16s %s" % (status + ":", ", ".join(ids)))
    if work.state.get("approved_branch"):
        print("01-spec-approved.patch: %s" % ("present" if os.path.exists(os.path.join(work.workdir, "01-spec-approved.patch")) else "missing"))
    if change and change.get("mode") == "pr":
        result = run(["gh", "api", "repos/%s/pulls/%d" % (change["repo"], change["number"])], check=False)
        if result.returncode == 0:
            head = json.loads(result.stdout)["head"]["sha"]
            print("PR: %s (pinned %s, now %s)" % ("MOVED" if head != change["head"] else "current", change["head"][:12], head[:12]))
    nxt = "spec-worktree.py %s apply --to checkout" % work.workdir if work.state.get("approved_branch") \
        else "spec-apply approve %s <ids>" % work.workdir if any(r["status"] == "Open" for r in work.rows) else "nothing pending"
    print("next: %s" % nxt)
    return 0


def cmd_remove(work, args):
    work.load(need_wt=False)
    repo_dir = work.state["repo_dir"]
    if os.path.isdir(work.wt):
        git("worktree", "remove", "--force", work.wt, cwd=repo_dir)
    build_wt = os.path.join(work.workdir, "spec-build")
    if os.path.isdir(build_wt):
        git("worktree", "remove", "--force", build_wt, cwd=repo_dir, check=False)
    if args.delete_branch:
        for b in (work.state["branch"], work.state.get("approved_branch")):
            if b:
                run(["git", "branch", "-D", b], cwd=repo_dir, check=False)
    os.remove(work.state_path)
    print("spec-wt removed; the ledger %s and the patch stay%s" % (LEDGER, "; branches deleted" if args.delete_branch else ""))
    return 0


def main(argv):
    parser = argparse.ArgumentParser(description="The spec worktree: proposed specification changes until approved and applied.")
    parser.add_argument("workdir")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("create")
    add = sub.add_parser("add")
    add.add_argument("--id", required=True)
    add.add_argument("--from", dest="src")
    add.add_argument("--file", dest="files", action="append", required=True)
    add.add_argument("--section")
    add.add_argument("--relation", required=True)
    add.add_argument("--basis", required=True, choices=("stated", "inferred"))
    add.add_argument("--auto", choices=("yes", "no"))
    add.add_argument("--depends")
    add.add_argument("--message")
    add.add_argument("--amend", action="store_true")
    approve = sub.add_parser("approve")
    approve.add_argument("ids", nargs="?")
    approve.add_argument("--clean", action="store_true")
    approve.add_argument("--by")
    reject = sub.add_parser("reject")
    reject.add_argument("ids")
    reject.add_argument("--by")
    reject.add_argument("--reason")
    build = sub.add_parser("build")
    build.add_argument("--partial", action="store_true")
    apply = sub.add_parser("apply")
    apply.add_argument("--to", choices=("checkout", "branch"), default="checkout")
    apply.add_argument("--dry-run", action="store_true")
    apply.add_argument("--force", action="store_true", help="apply although the PR moved")
    sub.add_parser("status")
    remove = sub.add_parser("remove")
    remove.add_argument("--delete-branch", action="store_true")
    args = parser.parse_args(argv)
    commands = {"create": cmd_create, "add": cmd_add, "approve": cmd_approve, "reject": cmd_reject, "build": cmd_build,
                "apply": cmd_apply, "status": cmd_status, "remove": cmd_remove}
    return commands[args.command](Work(args.workdir), args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

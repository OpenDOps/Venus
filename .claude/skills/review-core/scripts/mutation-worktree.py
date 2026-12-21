#!/usr/bin/env python3
"""mutation-worktree.py: the isolated git worktree where a review's pin (mutation) experiments run.

design-code-review-v2 Step 4c never edits the checkout, not even temporarily. A pin experiment
mutates one copy of a register rule and runs the touched suites to see whether any test notices,
and it does that in a detached git worktree cut from the checkout's HEAD. Everything the worktree
needs to be recreated after an interruption is kept next to it in the work directory:

    <workdir>/mutation-wt/                      the worktree, detached at the recorded base sha
    <workdir>/mutation-wt.state                 base sha, ref, creation time, what the baseline holds
    <workdir>/mutation-wt.baseline.patch        the checkout's uncommitted tracked changes (applied into the worktree)
    <workdir>/mutation-wt.baseline.untracked   the checkout's untracked files copied into the worktree (NUL-separated)
    <workdir>/mutation-wt.baseline.manifest     every file the baseline leaves modified or untracked, with its
                                                content digest: anything else in the worktree is a mutation

    mutation-worktree.py <workdir> create [--ref <sha>] [--path <dir>] [--max-bytes N]
        cut the worktree at <path> (default <workdir>/mutation-wt) from <ref> (default HEAD), apply the
        checkout's uncommitted tracked changes, copy its untracked files (each under --max-bytes, default
        16 MiB), and write the state and the manifest. Idempotent and resume-safe: when the state exists,
        the recorded base and baseline are reused, never re-read from a checkout that may have moved on.
    mutation-worktree.py <workdir> status
        exists? head == base? `mutated=N`: the files that differ from the baseline by content — a
        mutation left applied, a scratch test, a baseline change reverted.
    mutation-worktree.py <workdir> diff
        the exact patch of what is applied now; record it in 04-experiments.md.
    mutation-worktree.py <workdir> reset
        back to base + baseline (the code under review), verified against the manifest; exit 1 on residue.
    mutation-worktree.py <workdir> remove
        `git worktree remove` + prune. The state and baseline files stay, so `create` recreates the same
        worktree on a later `resume` or `recheck`.

The worktree lives inside the work directory (normally the git-ignored `.review-work/`), so the
checkout's status never shows it. Needs python3 (3.6+), git, and nothing else.
"""

import argparse
import datetime
import hashlib
import os
import shutil
import subprocess
import sys

STATE = "mutation-wt.state"
PATCH = "mutation-wt.baseline.patch"
UNTRACKED = "mutation-wt.baseline.untracked"
MANIFEST = "mutation-wt.baseline.manifest"
DEFAULT_MAX_BYTES = 16 * 1024 * 1024


def git(*args, cwd=None, check=True, input_bytes=None):
    """Run git, return stdout as bytes; exit with stderr on failure when check is set."""
    result = subprocess.run(["git"] + list(args), cwd=cwd, input=input_bytes, capture_output=True)
    if check and result.returncode != 0:
        sys.stderr.write("git %s failed:\n%s" % (" ".join(args), result.stderr.decode(errors="replace")))
        sys.exit(1)
    return result.stdout


def now():
    return datetime.datetime.now().strftime("%Y-%m-%d %H:%M")


def read_state(workdir):
    state = {}
    path = os.path.join(workdir, STATE)
    if os.path.exists(path):
        with open(path, encoding="utf-8") as handle:
            for line in handle:
                if "=" in line:
                    key, value = line.rstrip("\n").split("=", 1)
                    state[key] = value
    return state


def write_state(workdir, state):
    state["updated"] = now()
    with open(os.path.join(workdir, STATE), "w", encoding="utf-8") as handle:
        for key, value in state.items():
            handle.write("%s=%s\n" % (key, value))


def worktree_path(workdir, state):
    return state.get("path") or os.path.join(workdir, "mutation-wt")


def is_worktree(path):
    if not os.path.isdir(path):
        return False
    result = subprocess.run(["git", "-C", path, "rev-parse", "--is-inside-work-tree"], capture_output=True)
    return result.returncode == 0 and result.stdout.strip() == b"true"


def entries(path):
    """{file: status code} of every modified, deleted or untracked file in the worktree."""
    out = git("-C", path, "status", "--porcelain=v1", "-z", "--untracked-files=all").decode("utf-8", "surrogateescape")
    result = {}
    for item in out.split("\0"):
        if len(item) > 3:
            result[item[3:]] = item[:2]
    return result


def digest(filepath):
    if not os.path.isfile(filepath):
        return "missing"
    sha = hashlib.sha1()
    with open(filepath, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            sha.update(block)
    return sha.hexdigest()


def write_manifest(workdir, path):
    lines = []
    for file, code in sorted(entries(path).items()):
        lines.append("%s\t%s\t%s" % (code, file, digest(os.path.join(path, file))))
    with open(os.path.join(workdir, MANIFEST), "w", encoding="utf-8", errors="surrogateescape") as handle:
        handle.write("\n".join(lines) + ("\n" if lines else ""))


def load_manifest(workdir):
    manifest = {}
    path = os.path.join(workdir, MANIFEST)
    if os.path.exists(path):
        with open(path, encoding="utf-8", errors="surrogateescape") as handle:
            for line in handle:
                parts = line.rstrip("\n").split("\t")
                if len(parts) == 3:
                    manifest[parts[1]] = (parts[0], parts[2])
    return manifest


def deviations(workdir, path):
    """Files that differ from the baseline by content: (reason, code, file). Empty means the code under review."""
    manifest = load_manifest(workdir)
    current = entries(path)
    found = []
    for file, code in current.items():
        if file not in manifest:
            found.append(("new" if code == "??" else "not-in-baseline", code, file))
        elif manifest[file][0] != code or manifest[file][1] != digest(os.path.join(path, file)):
            found.append(("modified", code, file))
    for file in manifest:
        if file not in current:
            found.append(("reverted-to-base", "- ", file))
    return found


def apply_baseline(workdir, path, state):
    """Bring a clean worktree from base to base + baseline. Returns a description."""
    patch = os.path.join(workdir, PATCH)
    applied = "none"
    if os.path.exists(patch) and os.path.getsize(patch) > 0:
        with open(patch, "rb") as handle:
            data = handle.read()
        check = subprocess.run(["git", "-C", path, "apply", "--check", "--binary", "--whitespace=nowarn", "-"],
                               input=data, capture_output=True)
        if check.returncode == 0:
            git("-C", path, "apply", "--binary", "--whitespace=nowarn", "-", input_bytes=data)
            applied = "applied"
        else:
            applied = "failed: " + check.stderr.decode(errors="replace").strip().splitlines()[-1][:120]
    copied = skipped = 0
    listing = os.path.join(workdir, UNTRACKED)
    root = state.get("root", "")
    if os.path.exists(listing) and root:
        limit = int(state.get("max_bytes", DEFAULT_MAX_BYTES))
        with open(listing, encoding="utf-8", errors="surrogateescape") as handle:
            for rel in handle.read().split("\0"):
                if not rel:
                    continue
                source = os.path.join(root, rel)
                if not os.path.isfile(source) or os.path.getsize(source) > limit:
                    skipped += 1
                    continue
                target = os.path.join(path, rel)
                os.makedirs(os.path.dirname(target), exist_ok=True)
                shutil.copy2(source, target)
                copied += 1
    return "tracked_diff=%s untracked_copied=%d untracked_skipped=%d" % (applied, copied, skipped)


def cmd_create(workdir, args):
    root = git("rev-parse", "--show-toplevel").decode().strip()
    workdir = os.path.abspath(workdir)
    os.makedirs(workdir, exist_ok=True)
    state = read_state(workdir)
    reused = bool(state)
    if not reused:
        base = git("rev-parse", args.ref).decode().strip()
        state = {"base": base, "ref": args.ref, "root": root, "created": now(),
                 "path": os.path.abspath(args.path) if args.path else os.path.join(workdir, "mutation-wt"),
                 "max_bytes": str(args.max_bytes)}
        with open(os.path.join(workdir, PATCH), "wb") as handle:
            handle.write(git("diff", base, "--binary", cwd=root))
        excludes = []
        for candidate in (workdir, state["path"]):
            rel = os.path.relpath(candidate, root)
            if not rel.startswith(".."):
                excludes.append(":(exclude)" + rel.rstrip(os.sep))
        listing = git("ls-files", "--others", "--exclude-standard", "--full-name", "-z", "--", ".",
                      *excludes, cwd=root)
        with open(os.path.join(workdir, UNTRACKED), "w", encoding="utf-8", errors="surrogateescape") as handle:
            handle.write(listing.decode("utf-8", "surrogateescape"))
    path = worktree_path(workdir, state)
    if is_worktree(path):
        head = git("-C", path, "rev-parse", "HEAD").decode().strip()
        print("exists path=%s base=%s head=%s %s" % (path, state["base"], head,
                                                     "" if head == state["base"] else "DRIFTED"))
        return 0
    if os.path.exists(path) and os.listdir(path):
        sys.stderr.write("%s exists and is not a recorded worktree; remove it or pass --path\n" % path)
        return 1
    git("worktree", "add", "--detach", path, state["base"], cwd=root)
    description = apply_baseline(workdir, path, state)
    write_manifest(workdir, path)
    state.pop("removed", None)
    write_state(workdir, state)
    print("%s path=%s base=%s ref=%s %s" % ("recreated" if reused else "created", path, state["base"],
                                            state["ref"], description))
    return 0


def cmd_status(workdir, _args):
    state = read_state(workdir)
    if not state:
        print("missing state (no worktree was created in %s)" % workdir)
        return 0
    path = worktree_path(workdir, state)
    if not is_worktree(path):
        print("missing path=%s base=%s" % (path, state["base"]))
        return 0
    head = git("-C", path, "rev-parse", "HEAD").decode().strip()
    found = deviations(workdir, path)
    print("exists path=%s base=%s head=%s %s" % (path, state["base"], head,
                                                 "" if head == state["base"] else "DRIFTED"))
    print("mutated=%d" % len(found))
    for reason, code, file in found[:40]:
        print("  %s  %s  %s" % (reason, code.strip() or "?", file))
    return 0


def cmd_diff(workdir, _args):
    state = read_state(workdir)
    path = worktree_path(workdir, state)
    if not is_worktree(path):
        sys.stderr.write("no worktree at %s\n" % path)
        return 1
    sys.stdout.buffer.write(git("-C", path, "diff", "--binary"))
    for reason, _code, file in deviations(workdir, path):
        if reason == "new":
            sys.stdout.write("untracked: %s\n" % file)
    return 0


def cmd_reset(workdir, _args):
    state = read_state(workdir)
    path = worktree_path(workdir, state)
    if not is_worktree(path):
        sys.stderr.write("no worktree at %s\n" % path)
        return 1
    git("-C", path, "checkout", "-q", "--", ".")
    git("-C", path, "clean", "-fdq")
    description = apply_baseline(workdir, path, state)
    found = deviations(workdir, path)
    print("reset path=%s %s residual=%d" % (path, description, len(found)))
    for reason, code, file in found[:20]:
        print("  %s  %s  %s" % (reason, code.strip() or "?", file))
    return 0 if not found else 1


def cmd_remove(workdir, _args):
    state = read_state(workdir)
    if not state:
        print("nothing to remove")
        return 0
    path = worktree_path(workdir, state)
    if is_worktree(path):
        git("worktree", "remove", "--force", path)
    git("worktree", "prune")
    state["removed"] = now()
    write_state(workdir, state)
    print("removed path=%s base=%s (state and baseline kept for a later create)" % (path, state["base"]))
    return 0


def main(argv):
    parser = argparse.ArgumentParser(description="The isolated git worktree for a review's pin (mutation) experiments.")
    parser.add_argument("workdir")
    sub = parser.add_subparsers(dest="command", required=True)
    create = sub.add_parser("create")
    create.add_argument("--ref", default="HEAD")
    create.add_argument("--path")
    create.add_argument("--max-bytes", type=int, default=DEFAULT_MAX_BYTES)
    for name in ("status", "diff", "reset", "remove"):
        sub.add_parser(name)
    args = parser.parse_args(argv)
    if args.command == "create":
        return cmd_create(args.workdir, args)
    return {"status": cmd_status, "diff": cmd_diff, "reset": cmd_reset, "remove": cmd_remove}[args.command](args.workdir, args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

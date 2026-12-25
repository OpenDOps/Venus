# When closing one issue closes others

Used by every review skill's `recheck`, and by [implement-fixes](../implement-fixes/SKILL.md) after each merge. [scripts/issue-closure.py](scripts/issue-closure.py) runs the oracles, records the result and refuses to finish while a row is unread. It never edits the review file: the one writer of that file does.

Two rules carry the rest:

- **A link is a hint, never a closure.** Two issues can share a decision and still be two separate error returns: fixing one leaves the other.
- **A passing oracle is a candidate, never a closure.** The input may now stop at an earlier guard, with the defect still behind it. The code is read before the issue is closed.

## 1. Predict (Step 4, after the experiments)

For every pair of unfinished issues that share a decision, a register rule or a function named in **Where**, record how they relate in `<workdir>/04-links.json`:

| Relation | Meaning | Row |
| --- | --- | --- |
| `closes` | the fix of one should remove the cause of the other | `{"fix": "L3", "other": "L1", "relation": "closes", "why": "…"}` |
| `partly closes` | it removes one of the other's causes | the same shape |
| `independent` | each needs its own change | `{"issues": ["L1", "L3"], "relation": "independent", "why": "…"}` |
| `conflicts` | the two fixes cannot both land as written | the same shape; the conflict goes to the decision gate |

One `independent` or `conflicts` row may list several issues. `why` names the code, not the shared id.

Every scratch proof gets a `tests/<issue-id>/oracle.json` ([oracle.md](oracle.md) §4), so it can be run again. Then `issue-closure.py <workdir> check` must exit 0. It names each related pair with no row and each unusable oracle.

## 2. Run (after a fix, or after a push)

```
python3 .claude/skills/review-core/scripts/issue-closure.py <workdir> run --before <ref> --after <ref> [--fix L3]
```

- After a merge in `implement-fixes`: `--before` is the base just before the merge, `--after` is the base just after it, `--fix` is the merged unit's issue.
- In `recheck` of a change that moved: `--before` is the reviewed head, `--after` is the new head, without `--fix`. Several fixes in one push show **what** closed, not **which** change closed it.

The script runs the other issues' oracles at both commits, in its own worktree `<workdir>/closure-wt`. A clean exit with no sign that the test ran is not a pass.

| Before → after | Result | What happens |
| --- | --- | --- |
| fail → pass | `candidate` | read the code (§3) |
| fail → fail | `open` | nothing: the issue stays open |
| pass → fail | `regression` | read the code; reopen the issue unless the test is outdated |
| the test did not run, or failed in another way | `reread` | read the code |
| no runnable oracle, and the change touches a file the issue names | `reread` | read the code |
| an `Accepted` or `Overstated` issue whose files changed | `reread` | check that its reason still holds |
| no runnable oracle, and its files are unchanged | `untouched` | nothing |

The code of a PR whose author is not a member runs only with `--runner`, a container command ([change-source.md](change-source.md)).

## 3. Read and settle

Read the current code for each `candidate`, `regression` and `reread` row, then record the reading:

```
… issue-closure.py <workdir> resolve L1 --verdict closed --evidence "AnteHandle returns the GetParams error; no other path drops it"
```

| Verdict | When | In the review |
| --- | --- | --- |
| `closed` | the cause named in **Flow** is gone on every path in **Where** | `🟢 Done (closed by L3, <date>, commit <sha>)`; after a push, `closed by <before>..<after>`. The **Actual** paragraph says what removed the cause |
| `hidden` | the oracle passes, but only because an earlier check stops its input | stays `🔴 Open`; write an oracle that gets past that check |
| `open` | the defect is still there | stays `🔴 Open` |
| `reopened` | a finished issue is broken again, or its reason no longer holds | back to `🔴 Open`, with the reason |
| `holds` | the finished status is still right, or the failing test describes behaviour the fix changed on purpose | unchanged; an outdated test is corrected |

A merged issue (several findings in one) is `closed` only when each child's own test passes and each child was read.

`closed` does not add a regression test by itself. When the closed issue's scratch proof is not in the repository, add it with the fix or say in **Actual** why it is not needed.

`issue-closure.py <workdir> status` must exit 0 before the run or the recheck is reported. It fails while a row is pending, or while the review file disagrees with a verdict. Then run `clean`.

## 4. Artifacts

| File | Contents |
| --- | --- |
| `04-links.json` | the predicted relations |
| `tests/<issue-id>/oracle.json` | how to run that issue's proof again |
| `09-closures.json`, `09-closures.md` | each run with its rows and verdicts; the markdown is generated |
| `09-closure-logs/` | the output of each oracle at each commit |
| `closure-wt/` | the script's worktree, removed by `clean` |

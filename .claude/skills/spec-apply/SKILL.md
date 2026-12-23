---
name: spec-apply
description: Reviews, approves, builds and applies the specification changes a review or a spec audit left in its spec worktree and ledger (06-spec-changes.md, rows SD1…). Shows every proposed document edit with its A1–A5 verdict, its assessment and its conclusion, approves what --auto-approve-specs would or the rows a person names, rejects the rest, rebuilds a clean approved branch and 01-spec-approved.patch, and lands it on the change's branch — uncommitted to the checkout, or cherry-picked — after checking the PR did not move and the patch applies. Never pushes. Use when asked to approve, reject, generate or apply proposed spec changes, or to see what a review wants to change in the docs.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, shell, write and edit tools; git; `gh` signed in when the change is a PR (to tell whether it moved). Runs review-core/scripts/spec-worktree.py.
metadata:
  version: "1.0"
---

# Spec apply — approve and land the proposed specification changes

Every specification change a review or a [spec-audit](../spec-audit/SKILL.md) proposes is one commit in the spec worktree `<workdir>/spec-wt/` and one row of the ledger `<workdir>/06-spec-changes.md`, status `Open`, until it is approved. This skill is the only thing that approves, builds and **applies** them. The checkout is never edited by anything else; `apply` is the only command here that touches it.

`$ARGUMENTS` is a mode and `<workdir>` (the review's work directory, the one that holds `06-spec-changes.md`).

| Mode | Arguments | What it does |
| --- | --- | --- |
| `status` | `<workdir>` | the rows by status, the worktree branch, whether the PR moved, whether the patch is built, and the next command |
| `approve` | `<workdir> SD1,SD3` or `<workdir> --clean` `[--by <who>]` | marks rows `Approved` (a person) or `Approved (auto)` (`--clean`: what `--auto-approve-specs` would) with who and when |
| `reject` | `<workdir> SD2` `[--by <who>]` `[--reason <why>]` | marks rows `Rejected` |
| `build` | `<workdir>` `[--partial]` | rebuilds a clean branch `<branch>-approved` from the approved commits in ledger order and writes `01-spec-approved.patch`; refuses while a row is `Open` unless `--partial`; stops when an approved row stands on a rejected one |
| `apply` | `<workdir> --to checkout\|branch` `[--dry-run]` | lands the approved changes where the change's branch is checked out: `--to checkout` applies the patch and leaves it uncommitted; `--to branch` cherry-picks the commits. Checks anchors of every edited document, then marks the rows `Applied` |

Every mode is [../review-core/scripts/spec-worktree.py](../review-core/scripts/spec-worktree.py) under the name; run it, do not imitate it.

## Rules

| A row is | Without a flag | With `--auto-approve-specs` |
| --- | --- | --- |
| stated, additive (`adds`, `strengthens`, `stale`), A1–A5 all hold, low risk, no open side effect | waits for you | approved automatically |
| `contradicts`, or `amends` — rewrites a rule | waits for you | waits for you |
| read only from the code (`inferred`, `unconfirmed`) | waits for you | waits for you |
| a security, interface or architecture change; high risk; an open side effect | waits for you | waits for you |

- **The flag approves; it never applies.** Only `apply` edits the checkout. `--clean` is the same rule on demand.
- **Approving a contradiction is an answer.** The audit wrote it `Open` with the recommended wording and both quotes; approving it makes the matrix row `amends`, declared by the approval, and `spec-audit resume <workdir>` continues ([../review-core/spec-audit.md](../review-core/spec-audit.md) §9).
- **An `Open` row is not a rule.** No finding may rest on it; the review treats an issue that waits on it as waiting on an open decision.
- `build` refuses while a row is `Open` (unless `--partial`, which leaves the open ones out and says so) and stops when an approved row depends on a rejected one — by `--depends`, or because it was written over it and does not cherry-pick cleanly. Fix that by approving them together or by rewriting the change in `spec-wt` and `spec-worktree.py add --amend`.
- `apply` refuses when the PR moved since it was pinned, when the change's branch is not the one checked out, or when `git apply --check` fails. `--dry-run` runs the checks and lands nothing.
- `--to checkout` needs the change's branch checked out in the repository; the edits stay **uncommitted** so the user reviews them. `--to branch` cherry-picks the approved commits onto it.
- **Never push unless the user asks.** Never push a `private` change — an unpublished advisory or a private fork, as `00-change.md` says — to a public remote.
- After `apply`: anchors of every edited document are checked (`merge-review.py --check`); re-run the key-term search of each edited rule for stale restatements, as [../review-core/spec-sync.md](../review-core/spec-sync.md) §3 step 7 says; then the rows are `Applied`. Mark the review's Doc updates lines **landed** only now.
- `collect-change.py clean` refuses while an approved row is not applied: land it or reject it first.
- `SD` ids stay in the ledger, the specification report and the review — never in a document or a commit message. `status-colors.py <workdir>/06-spec-changes.md` keeps the markers (🟢 `Approved`, `Rejected`, `Applied`; 🟡 `Open`).

## Run

1. `status <workdir>`. Report the rows by status, each `Open` one with its conclusion (`01-spec-gate.md`), its assessment and the A1–A5 verdict from the specification report, and any `Risky` or `Undesirable` one named first.
2. For `approve`/`reject`: apply the decision with `--by <the user>`, show the resulting table, and say what is next (`build`, or the ids still open).
3. For `build`: run it; on a refusal, show the open or rejected rows it names and stop. On success, show the patch's files and the next command, `apply <workdir> --to checkout`.
4. For `apply`: run `--dry-run` first and show what would land; then apply as asked; show the anchor results, the rows `Applied`, and that the edits are uncommitted (`--to checkout`) or cherry-picked (`--to branch`). Remind: nothing was pushed.
5. Update the specification report's approval table and the review's *Specification audit* summary from the ledger; mark Doc updates lines landed only after `apply`.

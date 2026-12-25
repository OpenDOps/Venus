<!--
00-run.md — the review's status ledger. Written at Step 0, updated after every step.
`resume <workdir>` reads this file to find the first incomplete step.

target:   <reviewed document path>
step:     <plan step id or "whole document">
spec:     <pr | diff | docs | assumed audited>   (which specification audit applies; ../spec-audit.md §1)
author:   <member | not a member | —>   (a PR only; from 00-change.md. Not a member: its code runs only after `run-untrusted` or a yes to the Step 1a question, in a container)
untrusted-run: <flag | yes | no | —>   (a non-member PR only; `flag` when `--run-untrusted` was passed; `yes` or `no` after the question; `—` otherwise)
problem:  <issue #12, GHSA-…, description §2, commits | none stated>   (the problem sources of 00-change.md; ../spec-audit.md §4)
flags:    <blind | verify-tests | keep-tests | focus | run-untrusted | auto-approve-specs ...>
workdir:  <this directory>
review:   <path of the final review file (--out)>

| Step | Artifact(s) | Status | Notes |
| --- | --- | --- | --- |
| 1a Change | `00-change.md`, `change/` | pending | 1a–1h: `skipped` when no specification audit applies; 1a and 1c are skipped in `docs` mode; a non-member author without `--run-untrusted` waits here for the caller's answer |
| 1b Spec sources + problem | `01-spec-sources.md`, `01-spec-problem.md` | pending | the problem scope from the `--issue` sources, the advisory, the description or the commits; `none stated` when no source names one; each *expected after* split into clauses, and the calling framework when one calls the touched code |
| 1c Spec inventory | `01-spec-inventory.md` | pending | |
| 1d Spec rules | `01-rules.md` (rows with source and basis) | pending | step 1 Rules extends the same file; each *expected after* becomes an `acceptance` rule |
| 1e Divergence | `01-spec-matrix.md` (divergence, coverage, side effects, assessment) | pending | every `adds` / `amends` / `contradicts` row gets an assessment; an `important` rule is risk `high` |
| 1f Spec checks | `01-spec-findings.md`, `01-spec-problem.md` (spec verdict) | pending | |
| 1g Spec changes + alternatives | `spec-wt/`, `06-spec-changes.md`, `01-spec-parts.md`, `01-spec-alternatives.md` | pending | `spec-worktree.py create`, then one commit and one `SD` row per proposed edit, status Open; gated by A1–A5 (../decision-gate.md §9); `--auto-approve-specs` runs `approve --clean` after step 7; nothing applied. Then the parts, the alternatives and the scores (../spec-audit.md §6a) |
| 1h Spec gate | `01-spec-gate.md`, `spec-report.md`, `spec-brief.md`, `spec-brief.json`, `spec-brief.html` | pending | after `stop` or `redesign` every later step is `blocked: spec gate`: no review is written, the report and the brief stand; `redesign-part` lets the review start, limited on the replaced part's loci (../spec-audit.md §8) |
| 1 Scope | `01-scope.md` | pending | |
| 1 Rules | `01-rules.md` (rule register: ids, levels, loci filled in step 2) | pending | |
| 2 Context | `02-context.md`, `02-stored-records.json`, `02-stored-builds.md`, `02-frameworks.json` | pending | `stored-writers.py builds` exits 0 (../oracle.md §2a); `02-frameworks.json` lists every framework that calls the code, read from its pinned source, or `frameworks: []` with the reason (../oracle.md §2b); `02-context.md` carries the summary table; `experiment-check.py check --frameworks-only --code <reviewed code>` exits 0; `locus-pairs.py check` exits 0 |
| 3 Architect | `03-architect.md` | pending | |
| 3 Security | `03-security.md` | pending | |
| 3 Performance | `03-performance.md` | pending | |
| 3 Ordering | `03-ordering.md` | pending | skipped, with the reason, when Step 2 found no shared state with two or more independent writers or wakers |
| 4ab Verification | `04-verification.md`, `04-stored-values.json`, `01-spec-problem.md` (code verdict) | pending | leftover `clean` rows re-read and written under `## Grid re-read`; `stored-writers.py check` exits 0 before step 5; closes the audit's `check in code` side effects and writes each problem's code verdict in `spec-report.md` / `01-spec-problem.md` (the parent; never a role brief); `not solved` becomes an issue |
| 4c Experiments | `04-experiments.md`, `tests/<issue-id>/` (with `oracle.json`), `04-links.json` | pending | every Step 3 proposal has an outcome; `grid-check.py check` exits 0; `experiment-check.py check --code <reviewed code>` exits 0 (code a framework calls is tested through it, ../oracle.md §2b); `issue-closure.py check` exits 0 (../closure.md §1); pin experiments run in the mutation worktree `<workdir>/mutation-wt/` (`scripts/mutation-worktree.py`): record `base <sha>` here once cut, and its fate (removed / kept) when done; an interrupted experiment resumes from its `state` row. Scratch proofs stay in `tests/<issue-id>/` ([oracle.md](../oracle.md)); the checkout is not edited |
| 4d Challenge and merge | `04-challenge.json`, `04-challenge.md`, `04-challenge-logs/` | pending | one agent, `challenge issues`, watched with a 20-minute awake budget (`watch-agents.py --budget-seconds 1200`), stopped and `challenge.py stop` on `OVER_BUDGET`; `defend issues` upheld every close that has no person, `challenge.py check --code <reviewed code>` exits 0 and the parent read the place each overstated and merged row points to before step 5 (../challenge.md); note the counts: kept, merged, overstated, for a person |
| 5 Decisions + gate | `05-decisions.md` (decisions, decision × rule matrix, decision × decision matrix, verdicts) | pending | `D` decisions here; a spec-only addition is an `SD` row of `06-spec-changes.md` (A1–A5, `auto-approvable` or `needs-human`); autotake then spec sync for the `D`s |
| 6 Review | `<review>` (written as `review-part*.md` chunks, merged by `scripts/merge-review.py`), `spec-brief.md`, `spec-brief.json` and the page refreshed | pending | assembled from artifacts in chunks; a partial run leaves its parts here and resumes with the next one |
| 7 Spec sync | `06-spec-sync.md`, `06-spec-changes.md`, `spec-wt/` | pending | runs after every autotake, and on `sync` or the `spec-sync` skill; every edit is one `SD` row, Open; with `--auto-approve-specs` then `spec-worktree.py approve --clean`; skipped only when no decision was taken |
| Spec apply (later) | `01-spec-approved.patch`, the ledger rows `Applied` | skipped | by the user through the `spec-apply` skill: approve → build → apply; `collect-change.py clean` refuses while a row is approved and not applied |
| PR comments (later) | `08-pr-comments.json`, `08-pr-comments.md` | skipped | by the user through the `publish-pr-comments` skill: prepare the JSON, then `pr-comments.py` render, check, publish, or delete |
| Fixes (optional) | `07-fixes/` (`00-plan.json`, the schedule `00-plan.md`, one `<fix-id>.md` per fix, `logs/`, `<fix-id>-test.md` and `<fix-id>-recheck.md` when the oracle moved) | skipped | runs with the `implement-fixes` skill after the decisions; it writes the statuses `In progress`, `Testing`, `Done` of the review |

## Log

- <date> <step> <one line: what was done, counts, interruptions>
-->

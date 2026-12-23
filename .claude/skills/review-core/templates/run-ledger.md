<!--
00-run.md — the review's status ledger. Written at Step 0, updated after every step.
`resume <workdir>` reads this file to find the first incomplete step.

target:   <reviewed document path>
step:     <plan step id or "whole document">
spec:     <pr | diff | docs | assumed audited>   (which specification audit applies; ../spec-audit.md §1)
author:   <member | not a member | —>   (a PR only; from 00-change.md. Not a member: its code runs only with `run-untrusted`, in a container)
flags:    <blind | verify-tests | keep-tests | focus | run-untrusted ...>
workdir:  <this directory>
review:   <path of the final review file (--out)>

| Step | Artifact(s) | Status | Notes |
| --- | --- | --- | --- |
| 1a Change | `00-change.md`, `change/` | pending | 1a–1h: `skipped` when no specification audit applies; 1a and 1c are skipped in `docs` mode |
| 1b Spec sources | `01-spec-sources.md` | pending | |
| 1c Spec inventory | `01-spec-inventory.md` | pending | |
| 1d Spec rules | `01-rules.md` (rows with source and basis) | pending | step 1 Rules extends the same file |
| 1e Divergence | `01-spec-matrix.md` (divergence, coverage, side effects, assessment) | pending | every `adds` / `amends` / `contradicts` row gets an assessment; an `important` rule is risk `high` |
| 1f Spec checks | `01-spec-findings.md` | pending | |
| 1g Spec proposal | `01-spec-proposed.md`, `01-spec-proposed.patch` | pending | each proposal is an `SD`, gated by A1–A5 (../decision-gate.md §9); `unconfirmed` when read only from the code |
| 1h Spec gate | `01-spec-gate.md`, `spec-report.md` | pending | after `stop` every later step is `blocked: spec gate`: no review is written, the specification report stands |
| 1 Scope | `01-scope.md` | pending | |
| 1 Rules | `01-rules.md` (rule register: ids, levels, loci filled in step 2) | pending | |
| 2 Context | `02-context.md` | pending | |
| 3 Architect | `03-architect.md` | pending | |
| 3 Security | `03-security.md` | pending | |
| 3 Performance | `03-performance.md` | pending | |
| 3 Ordering | `03-ordering.md` | pending | skipped, with the reason, when Step 2 found no shared state with two or more independent writers or wakers |
| 4ab Verification | `04-verification.md` | pending | closes the audit's `check in code` side effects in `spec-report.md` (the parent; never a role brief) |
| 4c Experiments | `04-experiments.md`, `tests/<issue-id>/` | pending | pin experiments run in the mutation worktree `<workdir>/mutation-wt/` (`scripts/mutation-worktree.py`): record `base <sha>` here once cut, and its fate (removed / kept) when done; an interrupted experiment resumes from its `state` row. Scratch proofs stay in `tests/<issue-id>/` ([oracle.md](../oracle.md)); the checkout is not edited |
| 5 Decisions + gate | `05-decisions.md` (decisions, decision × rule matrix, decision × decision matrix, verdicts) | pending | `D` decisions here; a spec-only addition is an `SD` in `spec-report.md` (A1–A5); autotake then spec sync for both |
| 6 Review | `<review>` (written as `review-part*.md` chunks, merged by `scripts/merge-review.py`) | pending | assembled from artifacts in chunks; a partial run leaves its parts here and resumes with the next one |
| 7 Spec sync | `06-spec-sync.md` | pending | runs after every autotake, and on `sync` or the `spec-sync` skill; skipped only when no decision was taken |
| Fixes (optional) | `07-fixes/` (`00-plan.json`, the schedule `00-plan.md`, one `<fix-id>.md` per fix, `logs/`, `<fix-id>-test.md` and `<fix-id>-recheck.md` when the oracle moved) | skipped | runs with the `implement-fixes` skill after the decisions; it writes the statuses `In progress`, `Testing`, `Done` of the review |

## Log

- <date> <step> <one line: what was done, counts, interruptions>
-->

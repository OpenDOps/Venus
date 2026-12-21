<!--
00-run.md — the review's status ledger. Written at Step 0, updated after every step.
`resume <workdir>` reads this file to find the first incomplete step.

target:   <reviewed document path>
step:     <plan step id or "whole document">
flags:    <blind | verify-tests | keep-tests | focus | autofix-specs ...>
workdir:  <this directory>
review:   <path of the final review file (--out)>

| Step | Artifact(s) | Status | Notes |
| --- | --- | --- | --- |
| 1 Scope | `01-scope.md` | pending | |
| 1 Rules | `01-rules.md` (rule register: ids, levels, loci filled in step 2) | pending | |
| 2 Context | `02-context.md` | pending | |
| 3 Architect | `03-architect.md` | pending | |
| 3 Security | `03-security.md` | pending | |
| 3 Performance | `03-performance.md` | pending | |
| 4ab Verification | `04-verification.md` | pending | |
| 4c Experiments | `04-experiments.md` | pending | pin experiments run in the mutation worktree `<workdir>/mutation-wt/` (`scripts/mutation-worktree.py`): record `base <sha>` here once cut, and its fate (removed / kept) when done; an interrupted experiment resumes from its `state` row |
| 5 Decisions + gate | `05-decisions.md` (decisions, decision × rule matrix, decision × decision matrix, verdicts) | pending | |
| 6 Review | `<review>` (written as `review-part*.md` chunks, merged by `scripts/merge-review.py`) | pending | assembled from artifacts in chunks; a partial run leaves its parts here and resumes with the next one |
| 7 Spec sync (optional) | `06-spec-sync.md` | skipped | runs with `--autofix-specs`, `sync`, or the `spec-sync` skill |
| Fixes (optional) | `07-fixes/` (`00-plan.json`, the schedule `00-plan.md`, one `<fix-id>.md` per fix, `logs/`) | skipped | runs with the `implement-fixes` skill after the decisions; it writes the statuses `In progress`, `Testing`, `Done` of the review |

## Log

- <date> <step> <one line: what was done, counts, interruptions>
-->

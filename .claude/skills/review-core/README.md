# review-core — the modules every review skill shares

Not a skill: a folder of modules. A review skill owns its *analysis* — how it reads the code — and borrows everything around it from here, so that two reviews of the same target (a design review and a security audit) start from the same rules, end in the same decisions step, and write the same report.

| Module | Step | What it defines | Used by |
| --- | --- | --- | --- |
| [rule-register.md](rule-register.md) | 0–1 | the work directory and its artifacts (`.review-work/<stem>/`, header, ledger, shared file names); the scope and roadmap check; the documents by authority level (design > subplan > plan > readme); the **rule register** with stable ids and a `code locus` column of tagged sites (`delegates` / `independent` — two independent sites are a reuse finding); what later steps owe it; `--known` | design-code-review-v2, security-audit-review |
| [subagent-watch.md](subagent-watch.md) | 3 / Phase 2–3 / fixes | preventing 180s API turn timeouts (incremental read-batch → write-batch cadence, scoped reads on large glue files), watching spawned waves via `scripts/watch-agents.py` + `Monitor`, and automatically stopping & continuing or sharding stalled subagents | design-code-review-v2, security-audit-review, implement-fixes |
| [decision-gate.md](decision-gate.md) | 5 | extracting decisions; option notes; the Decision × rule and Decision × decision matrices; criteria C1–C7; the verdict `auto-takeable` / `needs-human`; `05-decisions.md` | design-code-review-v2, security-audit-review |
| [report.md](report.md) | 6 | assembling the review from the artifacts — **written in chunks (`review-part*.md`) and merged by `scripts/merge-review.py`**; the block order, the cut points and the extension points; the close report; shared statuses and conventions | design-code-review-v2, security-audit-review |
| [spec-sync.md](spec-sync.md) | 7 (optional) | aligning design, subplans, plan, and READMEs to the taken decisions — automatic for auto-takeable ones (`--autofix-specs`), manual after decisions taken by hand | design-code-review-v2, security-audit-review, the `spec-sync` skill |
| [scripts/merge-review.py](scripts/merge-review.py) | 6 | merges the review's chunk files (`review-part<N><letter>.md`, natural order, blank line between) into the review file, verifies every internal and cross-file markdown anchor against GitHub's slug rules, and removes the parts only when they all resolve; `--check <review-file>` runs the anchor check alone | report.md §1a, every review skill |
| [scripts/status-colors.py](scripts/status-colors.py) | 6, later | the color markers of every status of a review file (🟢 finished, 🟡 in hand or waiting, 🔴 to do): sets or corrects them, `--check` verifies | report.md at assembly; `implement-fixes`, `spec-sync`, a person taking a decision |
| [scripts/watch-agents.py](scripts/watch-agents.py) | 3 / Phase 2–3 / fixes | polls `<workdir>/agents.watch` (tail of each subagent's JSONL + artifact header) and emits `STALL_RETRY`, `STALL_IDLE`, `COMPLETE`, and `ALL_COMPLETE` for `Monitor` | design-code-review-v2, security-audit-review, implement-fixes |
| [scripts/mutation-worktree.py](scripts/mutation-worktree.py) | 4c | the isolated git worktree for pin (mutation) experiments: `create` (detached at the checkout's `HEAD` + uncommitted changes, base and baseline recorded so a later `create` recreates the reviewed code), `status` (which files differ from the baseline by content — a mutation left applied), `diff`, `reset` (back to base + baseline), `remove`. The checkout is never edited | design-code-review-v2 (Step 4c); any skill that needs a mutation experiment |
| [templates/](templates/) | — | [review-template.md](templates/review-template.md) (the review skeleton: decisions with verdicts on top, issues by severity), [artifact-header.md](templates/artifact-header.md), [run-ledger.md](templates/run-ledger.md), [known-findings.example.md](templates/known-findings.example.md) | all |

## Composition

```
Step 0–1  rule-register.md      shared input: work directory, scope, rule register      ── every skill
Step 2–4  the skill's own       code read, passes, verification, experiments           ── each skill individually
Step 5    decision-gate.md      shared decisions + auto-take verdicts                    ── every skill
Step 6    report.md             shared review file                                       ── every skill
Step 7    spec-sync.md          optional, --autofix-specs or sync                        ── every skill
fixes     implement-fixes       computed schedule, one worktree per fix, parallel agents, isolated e2e  ── after decisions
```

## The contract a skill must keep

The shared steps read only the artifacts, so a skill that wants to use them must:

1. **Write the shared files with the shared names and header** (rule-register.md §0): `00-run.md`, `01-scope.md`, `01-rules.md`, `02-context.md` with the register's `code locus` filled, its own `03-*` / `04-*` files, `05-decisions.md`. A skill adds files with its own suffix; it never renumbers the shared ones.
2. **Keep findings in the shared finding format:** `title`, `severity_proposal`, `when` (`Live` / `Latent (<precondition>)`), `where` (file and function names), `rules` (register ids the code breaks and the fix touches), `affects`, `flow`, `fix`, `trade_offs`, `needs_decision`, `proving_test`. A reuse finding (Kind `Reuse`) lists every copy in `where`, says whether the copies agree or diverge on a named input, and names the pin or its absence. Severity follows the shared rubric (the design review's reference.md), read for the skill's impact.
3. **Extract decisions with the shared rubric** — only when several reasonable fixes exist with different trade-offs, the documents do not choose one, and the choice changes a documented rule, operator-visible behaviour, interface, stored format, or the safety-vs-availability balance — and gate them; never state a verdict without the matrices.
4. **Write the review from the shared template, in chunks**, decisions first with their verdicts, issues by severity, the skill's own sections between the issues and the coverage material (report.md §1 item 5): one `review-part<N>.md` per template block in the work directory, each ≤ ~250 lines, merged by `scripts/merge-review.py` (report.md §1a) — never one oversized `Write`.
5. **Leave code and documents alone in review mode.** Fixes go through `implement-fixes`; document changes through `spec-sync`.
6. **Name every subagent** as below: spawned under a label that says what it is, never as a bare type.

## Subagent names

Every subagent a review skill spawns is spawned **under a name that says what it is**, as the Agent tool's `description` — `review architect`, `hunter injection`, `verify apply_body`, `fix C2` — and nothing else in it: the title, the severity and the worker are in the brief. That label is the agent's name wherever the run is watched: the transcript row (`general-purpose(review architect)`: the type is only the prefix, the label is what tells the rows apart), the task list, and every notice the parent gets back (`Agent "hunter injection" completed`, `failed`). Without it, three parallel role passes are three rows that read the same. Never the Agent tool's `name` parameter, and never `isolation` on the call: `name` exists only with agent teams enabled, and there it turns the spawn into a teammate running in the main session's working directory unless `isolation` is passed, whose worktree the harness cuts from the default branch. A review's agents are read-only in the parent's checkout and a fix's worktree is the one `implement-fixes` cuts, so neither applies.

| Skill | Agent | Name |
| --- | --- | --- |
| design-code-review-v2 | a role pass (Step 3) | `review <role>` — `review architect`, `review security`, `review performance`: the role ids of the `03-<role>.md` files and of `--focus` |
| design-code-review-v2 | a gap re-prompt, stall continuation, or sharded pass | `review <role> #<n>` (or `review <role> #<n>a`, `#<n>b` when a missing-artifact stall or large target is sharded; [subagent-watch.md](subagent-watch.md)) |
| security-audit-review | a hunter (Phase 2), one per ledger group; stall continuation | `hunter <group>`, `hunter <group> #<n>`, the group's slug ([its SKILL.md](../security-audit-review/SKILL.md), Agent names) |
| security-audit-review | a verifier (Phase 3); the `deep` second pass; stall continuation | `verify <candidate>`, `verify <candidate> #<n>`; `reverify <candidate>` |
| implement-fixes | an implementation agent, a later attempt or stall continuation, its verifier | `fix <id>`, `fix <id> #<n>`, `verify <id>` ([reference §6](../implement-fixes/reference.md#6-the-agent-brief), [subagent-watch.md](subagent-watch.md)) |
| every skill | the decision gate, the report, the spec sync | **no agent.** They run on the parent, the only writer of the shared files; an auto-take verdict is never a subagent's. A step that is ever moved into a subagent is named here first: `gate`, `report`, `sync` |

The agent id of a subagent's scratch directory (`scratch/<agent-id>/`) is its name with the spaces turned into hyphens: `review-architect`, `hunter-injection`, `verify-apply_body`.

## Skills that build on this

- [design-code-review-v2](../design-code-review-v2/SKILL.md) — three role passes (architect, security lens, senior developer), coverage ledger, rule locality (one register rule, one implementation: two independent sites are the Architect's reuse finding), edge-case experiments, and pin (mutation) experiments for reuse findings in an isolated worktree.
- [security-audit-review](../security-audit-review/SKILL.md) — attack surface, isolated hunters against a coverage ledger, fresh verifiers, Semgrep rules.
- [spec-sync](../spec-sync/SKILL.md) — the manual entry point of Step 7.
- [implement-fixes](../implement-fixes/SKILL.md) — implements the fixes whose decisions are taken, one worktree per fix, on a schedule it computes from the lines the fixes touch (the review's fix order is the tie-break); the orchestrator alone merges and alone writes the review file, and writes the documentation-only issues itself in a last wave.

When a module changes, change it here once; the skills reference it by link and keep no copy.

# Shared input step: the work directory, the scope, and the rule register

Used by every review skill as its Step 0 and Step 1 — [design-code-review-v2](../design-code-review-v2/SKILL.md), [security-audit-review](../security-audit-review/SKILL.md) — so that all of them start from the same artifacts and the same ids. What they produce here is what the shared downstream steps consume: the decision gate ([decision-gate.md](decision-gate.md)), the report ([report.md](report.md)), and spec sync ([spec-sync.md](spec-sync.md)).

## 0. Work directory and artifacts

A review is a multi-step job that can be long and can be interrupted (context limits, permission prompts, a crashed session). Every step therefore writes its output as **markdown files in one work directory**, and every later step reads only those file — never the conversation history.

- **Location:** `--workdir <dir>` if given; else `<target-document-dir>/.review-work/<target-stem>/` (for example `docs/.../search-scale/.review-work/scale-audit/`). Create it on start; add `.review-work/` to the repository's `.gitignore` if it is not ignored already. Two reviews of the same target (a design review and a security audit) use **the same** directory when they run one after the other: the second reuses `01-scope.md` and `01-rules.md`, and adds its own pass files.
- **One markdown file per step and per role pass**, each starting with the header in [templates/artifact-header.md](templates/artifact-header.md) (`step`, `role`, `status: complete|partial`, `date`, `inputs`), so a file is self-contained and resumable. A `partial` file is re-done from scratch; a `complete` one is never repeated.
- **Ledger:** [templates/run-ledger.md](templates/run-ledger.md) is `00-run.md`: target, step, flags, work directory, review path, a status row per step (`pending` / `in_progress` / `complete` / `skipped`), and a log line per finished step. Update it after every step; `resume` reads it and continues at the first incomplete step.
- **Shared names, numbered by step, not by skill:**

| File | Step | Written by | Contents |
| --- | --- | --- | --- |
| `00-run.md` | 0 | every skill | the ledger |
| `00-change.md`, `change/`, `change-wt/` | 1a | `scripts/collect-change.py` | the pinned change of a PR or a local diff: commits, files, references, texts, the base and head version of each spec ([change-source.md](change-source.md)) |
| `01-spec-*.md`, `spec-report.md`, `spec-brief.md`, `spec-brief.json`, `spec-brief.html`, `spec-brief-data.js` | 1b–1h | the parent | the specification audit: sources, the problem scope (`01-spec-problem.md`, its code verdicts filled in step 4ab), inventory, the divergence matrix with coverage, side-effects and assessment tables, findings, the alternatives with their scores (`01-spec-alternatives.md`), gate — then `spec-report.md`, the **specification report** that holds the audit with its problem verdicts, change conclusions, approval table and specification decisions (`SD`), and `spec-brief.md`, the **brief** a person reads to decide, with its page `spec-brief.html` drawn from `spec-brief.json`, refreshed in step 6; the review carries only a summary ([spec-audit.md](spec-audit.md) §4, §6a, §10, §11). Present only when the audit applies |
| `spec-wt/`, `spec-wt.state.json`, `06-spec-changes.md`, `01-spec-approved.patch` | 1g, 7, later | [scripts/spec-worktree.py](scripts/spec-worktree.py) | the **spec worktree** — a git worktree where every proposed document edit is one commit and one row `SD` of the ledger `06-spec-changes.md` (`Open` → `Approved` / `Rejected` → `Applied`); `01-spec-approved.patch` once built. The checkout is never edited; the [spec-apply](../spec-apply/SKILL.md) skill approves, builds and applies. `collect-change.py clean` refuses while a row is approved and not applied |
| `01-scope.md` | 1 | every skill | roadmap scope (shipped vs. deferred), documents read by authority level |
| `01-rules.md` | 1 | every skill | the **rule register** (§1) |
| `02-context.md` | 2 | the skill's code read | code map (dedicated core files + scoped function/line spans for large multi-feature glue files), Domain Context Profile or attack-surface map, locus inventory, event model when shared state has two or more independent writers or wakers, per-rule & per-boundary coverage map (flagging any test-only bypass helpers reachable from production builds); the register's `code locus` column filled |
| `agents.watch` | 3 / fixes | the parent | transient tab-separated manifest of spawned subagents (`label`, `agent_id`, `output_jsonl`, `artifact_path`, `state`) polled by [scripts/watch-agents.py](scripts/watch-agents.py) ([subagent-watch.md](subagent-watch.md)) |
| `03-*.md` | 3 | each role pass or phase | findings in the shared finding format, the coverage grid or ledger of that pass, proposed experiments |
| `04-verification.md`, `04-experiments.md` | 4 | the parent | verified findings with a verdict per candidate, merges, `--known` table, chains; experiments with outcomes — a pin (mutation) experiment with a write-ahead `state` row, its mutation and command written before they run. Each kept finding's oracle (kind, input, failing assertion, observed failure) is recorded here and on the issue's **Test** line ([oracle.md](oracle.md)). A skill adds its own `04-<name>.md` (rules, scanner output) |
| `tests/<issue-id>/` | 4 | the parent | the **scratch proof** of that issue: the test that ran, and `README.md` with the kind, the command, the failing assertion, and the observed failure ([oracle.md](oracle.md)). Kept for every `negative` or `pin` issue whose test ran. The checkout is never edited; the files live here so `implement-fixes` can copy them |
| `mutation-wt/` + `mutation-wt.state`, `mutation-wt.baseline.*` | 4c | [scripts/mutation-worktree.py](scripts/mutation-worktree.py) | the design review's isolated git worktree for pin experiments (detached at the recorded base sha, the checkout's uncommitted changes applied), with the base, the baseline patch, the untracked list and the per-file manifest that let `resume` recreate the code under review and tell a mutation from the baseline. The checkout is never edited for an experiment ([design-code-review-v2](../design-code-review-v2/SKILL.md), Step 4c) |
| `05-decisions.md` | 5 | every skill | decisions, option notes, the two matrices, verdicts ([decision-gate.md](decision-gate.md)) |
| `review-part*.md` | 6 | the parent | **transient** chunks of the review, one per template block (`review-part0.md` the short specification audit summary, only when the specification was audited; `review-part1.md` header→decisions; `review-part2.md` issues — `2a`, `2b` when split —; `review-part3.md` extensions + verification material), merged by `scripts/merge-review.py`, which removes them once every anchor resolves ([report.md](report.md) §1a). On `resume`, parts that exist are complete by construction: keep them and continue with the next chunk |
| `06-spec-sync.md` | 7 | spec sync | [spec-sync.md](spec-sync.md) |
| `07-fixes/` | fixes | implement-fixes | [implement-fixes](../implement-fixes/SKILL.md) |

A skill may add files with its own suffix (`03-security-hunters.md`, `04-rules.md`, `architecture.md`, `coverage-ledger.json`); it never renumbers or renames the shared ones.

## 0a. Is the specification audited first?

Decided before §1, by the table in [spec-audit.md](spec-audit.md) §1: a **PR** always; code with **no specification and no plan** always (from the diff); code or a step **with** a specification only with `--spec-audit`. Then run that module; §1 starts only when its gate lets it. The base specification is then the proposed one, and its work directory is this one. In every other case write *specification assumed audited*, or what `scripts/spec-gate.py <workdir> stale` answers, into the review header.

## 1. Scope, roadmap check, documents by authority level, rule register

1. **Read the target document** (and the documents it links as its design, when the target is a single step or a plan). If a plan has several steps and none was named, ask which step or whether to review the whole document.
2. **Scope-vs-roadmap check.** Inspect sibling plan, roadmap, board/state, and non-goals files — in every mode; `--blind` excludes prior *review/audit/issues* files, never the plan or roadmap — to separate **shipped scope** from **explicitly deferred or unstarted milestones**. Record deferred items as roadmap context, so stubs and unimplemented future steps are never misreported as live defects.
3. **Collect the documents by authority level.** Follow the target's links: the design of record (level 1), the subplans that refine it (level 2), the implementation plan and its board/state (level 3), the READMEs (level 4). Use every level the project has; a missing level is recorded as missing, never invented. The minimum is the design document — when the target *is* the plan, follow it up to its design; when the project has only a design, that is the register's source. A lower level may refine a higher one, never contradict it.
4. **Build the rule register** (`R1`, `R2`, …) for the shipped scope — one row per normative statement:

```
step:    1
role:    parent
status:  complete
date:    <YYYY-MM-DD HH:MM>
inputs:  <documents read, by level>

levels present: design, subplan, plan, readme        (list what exists; "none found" for the rest)

| id | level | source | statement | kind | code locus (filled in Step 2) |
| --- | --- | --- | --- | --- | --- |
| R1 | design | design.md#takeover | "Fewer than that reachable: that set's writes wait." | rule | writer.rs::claim |
| R2 | design | design.md#interfaces | hooks: `on_lost(set, tags)` — owner redoes discarded work | interface | owner.rs::on_lost |
| R3 | plan | plan.md#12-step-join | Do not remove a copy before its successor is `in_sync`. | do-not | layout.rs::place_set |
| R4 | plan | plan.md#gate | Exit: two processes, one dies, the other writes within one lease. | exit | tests/ha.rs |
| R5 | design | design.md#framing | "A data payload that opens as a JSON object is a content event." | rule | `sseclass::OpensAsJSONObject` (the implementation); `engine::scanChunk` (delegates → OpensAsJSONObject); `filters::assembleSSEBody` (independent: trims space and tab only) |
```

   - **`source priority` and `basis`**, two more columns after `source`, only when the specification was audited: `S1`–`S4`, and `stated` or `inferred` ([spec-audit.md](spec-audit.md) §2–§3). A register without them is all `stated`. A finding that rests only on an `inferred` rule is not a conformance finding.
   - **Stable ids.** Numbered once per review and never renumbered; a rule added later (a recheck, a spec sync) gets the next number. The `source` column carries the exact heading anchor, so an id can be re-derived from a later revision. Later steps cite ids, never prose.
   - **`kind`** ∈ `rule` | `invariant` | `do-not` | `table-row` (a table cell that states behaviour) | `default` (a knob, its value and meaning) | `interface` (hook signatures, API surface, table and field shapes, record formats, env and CLI names) | `ownership` (who does what, who never does what) | `acceptance` (a documented scenario and its test) | `gate` | `exit` | `deferred` (a rule of a step that is not shipped; visible, never blocking).
   - **What to collect:** every functional requirement, invariant, Do-not, behaviour-stating table row, default, interface, ownership line, non-functional target (latency, memory, durability, availability), acceptance scenario with its test command, and every plan gate and exit criterion. For a security audit, also every rule that states who may write what, what is validated, and what is fenced: those are the invariants the hunters check.
5. **Persist:** write `01-scope.md` and `01-rules.md`; mark step 1 `complete` in `00-run.md`.

## 2. What the later steps owe the register

- **Step 2 (code read):** fill the `code locus` column — **one tagged entry per implementation of each rule**, or `not found` (a rule with no locus is either unimplemented or not found yet; both are findings). The tags: `delegates → <locus>` when the site's body calls the one implementation (or both call a third; forwarding wrappers are this) and `independent` when the site's body carries the rule's own comparison, trim, literal, rewrite or bound — identical text counts as independent, and two named constants with one value and one meaning are two independent sites. **Two `independent` entries are a reuse finding** (the design review's Architect checks each pair against the layer rules; [../design-code-review-v2/reference.md](../design-code-review-v2/reference.md), Architect item 2), and sites that classify some input differently are a correctness finding; a rule with no register row whose logic is duplicated is recorded as `unregistered:<name>` until a review proposes the row. Also record scoped function/line spans for large multi-feature glue files (>500 lines where only a small slice touches the target) so Step 3 subagents do not bloat context on unrelated subsystems, and key the coverage map by rule id and trust boundary (rule/boundary → test functions, actual input shapes exercised, untested boundary/degenerate classes, and any test-only bypass helpers reachable from production builds).
- **Findings** carry a `rules` field: the ids the code breaks and the ids the fix touches. A reuse finding's `where` lists every site, and its `proving_test` is the mutation a pin experiment applies (Step 4c, in the mutation worktree). Every kept finding carries an oracle ([oracle.md](oracle.md)): kind, input, the assertion that fails on the reviewed code, the observed failure, and a link to `tests/<issue-id>/` when a scratch proof ran.
- **Decisions** cite rules per option in the option notes ([decision-gate.md](decision-gate.md)).
- **Spec sync** edits the documents through the register's anchors and keeps it current.

## 3. `--known <file>` (optional, any review)

A plain list of earlier finding titles, one per line (see [templates/known-findings.example.md](templates/known-findings.example.md)): questions, not conclusions, so it is compatible with `--blind`. During verification, each title is located in the code and recorded as `reproduced → <issue id>` (or a linked sibling issue), `already fixed`, `not reproducible (why)`, or `untested (blocked)`. A known finding that is not reproduced is an explicit row, never a silent omission; a `--known` title is never promoted to an issue without re-verifying it in source.

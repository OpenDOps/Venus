---
name: design-code-review-v2
description: Domain-agnostic design-vs-code review skill. Dynamically derives a Domain Context Profile (archetype, unit of work, scarce resources, trust boundaries, dev-vs-production delta) from the reviewed document and code, runs three isolated role passes (architect, security lens, senior developer) with universal principles (resource/amplification accounting, dev-vs-prod delta, degenerate-input matrix, concurrency/async), synthesizes cross-role failure chains, proposes and executes self-contained edge-case verification tests to confirm or disprove uncertain findings, and writes a structured review file with a Decisions block on top and severity-ordered Issues below. Use when asked to review, recheck, or audit any design doc or step-by-step plan against its implementation and resolve decisions into fixes.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, shell, write, and edit tools; uses subagents for isolated role passes when available.
metadata:
  version: "2.1"
---

# Design and code review (v2 — adaptive, domain-agnostic)

Review any design document or step-by-step plan against the code that implements it — without hardcoding assumptions about the target's domain, language, or stack. Derive the domain profile from the document and code, run three isolated role passes, synthesize compound failures across roles, empirically test the sharpest edge cases, and write a review file whose decisions sit at the top.

Read [reference.md](reference.md) for the domain-profile template, universal role lenses, severity and decision rubrics, and house conventions. Write the review from [templates/review-template.md](templates/review-template.md).

## Inputs and modes

`$ARGUMENTS` names a mode. Without a mode word, a plan or design document means `review`, and an existing review file means `resolve`.

| Mode | Arguments | What it does |
| --- | --- | --- |
| `review` | `<doc-path>` `[--step <id or number>]` `[--out <file>]` `[--workdir <dir>]` `[--focus architect\|security\|performance]` `[--verify-tests\|--no-verify-tests]` `[--keep-tests]` `[--blind]` `[--known <file>]` | Derive the domain profile, run three role passes + cross-role synthesis + edge-case tests, and write the review file. Every step persists its artifacts to the work directory (see "Intermediate artifacts" below). `--blind` ignores sibling review files in the folder (for clean baselines or A/B comparisons). `--known <file>` is a plain list of earlier finding titles (one per line) to **re-verify as a checklist** during Step 4a — compatible with `--blind`, because it supplies questions, not conclusions. `--verify-tests` is on by default for fast, self-contained unit/mock tests (cleaned up after running unless `--keep-tests`). |
| `resume` | `<workdir>` `[--from step-3\|step-4\|step-5]` | Continue an interrupted review from its persisted artifacts: reload the newest complete artifact per step and re-run only the steps that were not completed. Never repeats a step whose artifact is complete unless `--force` is passed. |
| `recheck` | `<review-file>` | Re-read every open issue against the current code; add a revalidation note, adjust severities, mark fixed issues done. |
| `resolve` | `<review-file>` `[--decision D1=2 …]` `[--recommended]` `[--only H1,M2 …]` | Take the open decisions, implement fixes in fix order, promote edge-case reproducers to permanent regression tests, run tests, update statuses and docs. |

## Intermediate artifacts (one work directory per review)

A review is a multi-step job that can be long and can be interrupted (context limits, permission prompts, a crashed session). Every step therefore writes its output as **markdown files in one work directory**, and every later step reads only those files — never the conversation history.

- **Location:** `--workdir <dir>` if given; else `<review-file-dir>/.review-work/<review-stem>/` (for example `docs/.../search-scale/.review-work/scale-audit-v2/`). Create it on start; add `.review-work/` to the repo's `.gitignore` if it is not ignored already.
- **One markdown file per step and per role pass**, each starting with a small header (`step`, `role`, `status: complete|partial`, `date`, `inputs`), so a file is self-contained and resumable:

| File | Written by | Contents |
| --- | --- | --- |
| `00-run.md` | Step 0 | Target document, step, mode flags, work directory path, the per-step status ledger (`pending` / `in_progress` / `complete`), and a short log line per finished step. Update the ledger after every step. |
| `01-scope.md` | Step 1 | Roadmap scope (shipped vs. deferred), the rule inventory `R1..Rn`. |
| `02-context.md` | Step 2 | Code map (file → responsibility, line counts, largest first), Domain Context Profile, **Locus inventory**, Coverage map. |
| `03-architect.md`, `03-security.md`, `03-performance.md` | Step 3 (one per role pass) | That role's findings in the finding format, **the `CHECKED` coverage grid** (one verdict per checklist item × locus), and proposed edge-case experiments. Marked `status: complete` only when every grid row carries a verdict. |
| `04-verification.md` | Step 4a + 4b | The merged verified findings list with a verdict per candidate (`confirmed`, `latent`, `dropped` + reason), duplicate merges (each merged child keeps a line in its parent's flow), sibling-review links, the **`--known` re-verification table** (per earlier title: `reproduced → issue id`, `already fixed`, `not reproducible`, `untested`), and the synthesized cross-role failure chains with their verification notes. |
| `04-experiments.md` | Step 4c | Each verification experiment: hypothesis, issue id, the exact test input/code, command run, outcome (`Confirmed` / `Disproved` / `Blocked`), and observed output. Scratch test files are recorded here (path + code) before cleanup so they can be re-run or promoted. |
| `05-decisions.md` | Step 5 | Each decision with its one-sentence choice, context & data flow, diagram, options, trade-offs, impact, and the "Why does this exist?" invariant notes. |

- **Role agents write their own file:** when role passes run as subagents, each agent writes `03-<role>.md` directly (its only write) and returns a one-paragraph summary. The parent never holds a full role report only in conversation memory.
- **Resuming:** `resume <workdir>` reads `00-run.md` for the ledger, loads the newest `status: complete` artifact for each finished step, and continues with the first incomplete step. A `partial` file is re-done from scratch (the step is re-run, the file overwritten). Steps 4 and 5 depend only on `01`–`04`, so they can always be continued from disk after an interruption at step 3 or 4; step 6 (the final review) is always regenerated from the artifacts.
- **Final review from artifacts:** Step 6 assembles the review file *from the artifacts*, not from memory, so the review can be regenerated or re-rendered at any time from the work directory.

## Coverage ledger (closes the attention gap)

A long checklist is a list of "consider X" prompts, and a reader under load silently skips some. The ledger turns "did the reader feel like checking X?" into a mechanical gap the parent can see and fill.

- **Locus inventory (Step 2):** besides files, list every place a checklist item can land, as `file::function` rows: public entry points (API, handlers, CLI, env parsing), persisted columns / record fields, configuration knobs, every parse of a peer/network/file reply (including error-text classification sites), every state transition of every stateful entity, every lock / serialized connection / background task, every external I/O call. Aim for completeness over brevity — a 200-row inventory is normal for a 15k-line target. Write it into `02-context.md`.
- **Coverage grid (Step 3):** each role agent must output a `## CHECKED` table with one row per **(its checklist items) × (applicable loci)**: `| checklist item | locus | verdict | note |`, verdict ∈ {`clean`, `finding → <id>`, `n/a (why)`}. Items that apply to the whole system (e.g. "dev-vs-prod delta: addressing") are instantiated per locus class, not hand-waved. **An artifact with blank rows, or with fewer rows than applicable loci × items, is `status: partial`.**
- **Gap re-prompt (Step 3, parent):** when a role returns, count its `CHECKED` rows against the inventory. For every unaddressed (item × locus), send the agent (or a fresh agent with the same brief) a follow-up listing **only the blank rows** — never a hypothesis — and append the answers to its `03-<role>.md`. Repeat until the grid is full or the locus is marked `n/a` with a reason.
- **Merge without loss (Step 4a):** when findings are consolidated into a parent issue, every merged child keeps its own numbered line in the parent's **Flow** and its own test, so a sub-finding never disappears in deduplication.
- **`--known` re-verification (Step 4a):** for each title in the `--known` file, locate the code it describes and record `reproduced → <new issue id>` (or `→ <linked sibling issue>`), `already fixed`, `not reproducible (why)`, or `untested (blocked)`. A known finding that is *not* reproduced becomes an explicit row, not a silent omission. Never promote a `--known` title to an issue without re-verifying it in source.
- **Library facts are findings too:** when a check depends on a framework/SDK/protocol default (message caps, default `RETURN` shapes, session-state semantics, timeouts), record it as an experiment proposal (Step 3) rather than dropping it; Step 4c measures it.

## Review workflow

Do the steps in order. Do not edit production code in `review` mode; the output is the review file, empirical test results, and the open decisions. **After every step, write that step's artifact file to the work directory and update the status ledger in `00-run.md` before starting the next step** (see "Intermediate artifacts").

### 0. Run setup

Create the work directory, write `00-run.md` (target, flags, ledger with every step `pending`), and check whether the directory already holds artifacts of an interrupted run: if it does and the mode is `resume`, jump to the first incomplete step instead of re-running finished ones.

### 1. Scope, roadmap check, and rule inventory

1. Read the target document (and linked design docs if reviewing a single step). If a plan has several steps and none was named, ask which step or whether to review the whole document.
2. **Scope-vs-Roadmap check:** Inspect sibling plan, roadmap, board/state, and non-goals files (even in `--blind` mode — `--blind` excludes prior *review/audit/issues* files, never the plan or roadmap itself) to separate **shipped scope** from **explicitly deferred or unstarted milestones**. Record deferred items as roadmap context so stubs or unimplemented future steps are never misreported as live bugs.
3. Extract a numbered rule inventory (`R1`, `R2`, …) for the shipped scope: every functional requirement, invariant, Do-not rule, non-functional target (latency, memory, durability, availability), and acceptance scenario with its test command.
4. **Persist:** write `01-scope.md`; mark step 1 `complete` in `00-run.md`.

### 2. Code map and Domain Context Profile

1. Locate every source and test file implementing the target by tracing from the document's entry points, identifiers, schemas, config knobs, and test commands.
2. Read every related source file completely, in chunks when large. Never review from search excerpts alone.
3. Build the **Domain Context Profile** (using the structure in [reference.md](reference.md)):
   - **System archetype(s):** what kind of system this is (derived from the code and doc, never assumed).
   - **Unit of work & scarce resources:** the primary unit flowing through the system, every resource that is bounded or costly, and what grows over time.
   - **Trust boundaries & actors:** every distinct producer of input and where its data enters the system.
   - **Dev-vs-production delta:** every assumption that holds in local/test runs but changes in real deployments.
   - **Stateful entities & knobs:** every state machine, persistent store, and configurable parameter.
4. Record the **Code map** (file → responsibility, with line counts, largest first), the **Locus inventory** (see "Coverage ledger"), and the **Coverage map** (documented scenario/rule → test function, what it actually proves, what it misses or races on).
5. **Persist:** write `02-context.md`; mark step 2 `complete` in `00-run.md`.

### 3. Three isolated role passes (strictly read-only)

**Strict phase separation:** Role passes are **read-only code analysis only** — zero test runs, zero builds, zero report formatting. Dedicate 100% of their budget to deep, end-to-end reading of the source files, starting with the **largest core files first** (not the smallest peripheral helpers). All test execution happens later in Step 4c, only after all three role reports have been returned and verified.

Run three passes over the same code using the **Domain Context Profile** + each role's universal checklist in [reference.md](reference.md):

- **Architect:** spec conformance & contradictions; state machines, dead/split states & crash points; ownership & ordering; **End-to-End Resource & Amplification Accounting** (trace one unit of work at `0`, `1` extreme outlier, and `1000×` sustained scale); **Dev-vs-Production Delta** across six universal axes.
- **Security lens:** trust-boundary inventory; **Degenerate-Input Matrix** across five universal classes (numeric extremes, size extremes, sink syntax/delimiters, failure handling/panics/silent fallbacks, state-machine traps); authority & isolation. Escalate to `security-audit-review` when findings exceed a couple of issues or a trust boundary changed.
- **Senior developer:** hot-path complexity & amplification; memory footprint & streaming; locks, contention & races; async & non-blocking progress; external-call / I/O efficiency.

When subagents are available, run the three passes in parallel as separate read-only agents. Brief each one with the document path, shipped-vs-deferred roadmap scope (Step 1), the Domain Context Profile, the rule inventory, the code map (ordered largest core files first), the **Locus inventory**, its own checklist, the finding format, the **`CHECKED` grid requirement** (one verdict per checklist item × applicable locus; blank rows make the artifact partial), and **the path of the artifact file it must write** (`03-architect.md`, `03-security.md`, `03-performance.md`) — **never** your own hypotheses. In `--blind` mode, instruct every agent not to read sibling review/issue files. Each agent writes its own artifact file as its only write and returns a one-paragraph summary; if an agent is interrupted, its partial file stays `status: partial` and only that pass is re-run on resume.

Each finding returns: `title`, `severity_proposal`, `when` (`Live` or `Latent (<precondition>)`), `where` (file and function names, never line numbers), `affects`, `flow` (numbered steps), `fix`, `trade_offs`, `needs_decision`, and `proving_test`. Each pass also returns its `CHECKED` grid and up to 5 proposed **edge-case experiments** targeting uncertain or high-impact hypotheses, including any that depend on a library/SDK default.

**Gap re-prompt:** when a role returns, compare its `CHECKED` rows with the Locus inventory × its checklist. Send every blank (item × locus) back to that agent (or a fresh one with the same brief) as a list of rows to fill — never as a hypothesis — and append the answers to its `03-<role>.md`. Only then is the pass complete.

**Persist:** the three `03-*.md` files (each `status: complete` only when its grid is full and the role read the whole code map); mark step 3 `complete` in `00-run.md` once all three are complete.

### 4. Verify, merge, and synthesize cross-role chains

This step reads only `01-scope.md` … `03-*.md`; it never depends on conversation memory, so it can be run or continued from disk at any time.

1. **Verify (Step 4a):** Re-read the exact code path for every finding. Keep only confirmed paths; downgrade uncertain preconditions to `Latent`; drop unconfirmed paths (or note them as open questions). Merge duplicates across roles **without loss** (each merged child keeps a line in the parent's flow and its own test). Unless `--blind` is set, drop what sibling reviews already track and link them instead. Then run the **`--known` table**: for each earlier finding title supplied, re-verify it in source and record `reproduced → id`, `already fixed`, `not reproducible`, or `untested`.
2. **Cross-Role Failure-Chain Synthesis (Step 4b):** With all three verified reports in front of you, explicitly hunt for **compound chains across roles** that no single isolated pass could see:
   - *Performance bottleneck / contention → timeout or cancellation → Architect state corruption or split state*
   - *Degenerate / outlier input → panic or tight retry loop → Availability outage for unrelated work*
   - *Trust-boundary or parsing gap → persistent state poisoning → permanent replay/recovery loop*
   - *Dev-vs-production assumption → silent failure or data loss under real deployment conditions*
   Verify every synthesized chain in the source code and promote/merge it into the findings list.
3. **Persist:** write `04-verification.md` — the merged verified list with a verdict per candidate (`confirmed`, `latent`, `dropped` with reason), the duplicate merges (children listed under their parent), the `--known` re-verification table, sibling-review links, and the synthesized chains with their verification notes; mark step 4ab `complete` in `00-run.md`.
4. **Edge-Case Test Verification (Step 4c, unless `--no-verify-tests`):** Run **only after** Steps 3, 4a, and 4b are complete so test execution never starves code reading. Select the highest-impact or empirically uncertain findings (especially parsing, boundary values, outlier sizes, error classification, truncated streams, concurrent/reordered transitions) and turn them into minimal, self-contained edge-case tests derived from the Domain Context Profile:
   - Run existing fast unit suites plus the self-contained scratch edge-case tests without modifying production code.
   - Record every experiment in `04-experiments.md` **as it finishes** (hypothesis, issue id, test code, command, outcome, observed output) so an interruption loses nothing: **Confirmed** (with observed failure/output), **Disproved** (drop the finding and explain why), or **Blocked** (needs unavailable infra; keep the ready-to-run test sketch).
   - Clean up temporary scratch tests after collecting output (unless `--keep-tests` is passed); their code stays recorded in `04-experiments.md`.
   - Mark step 4c `complete` in `00-run.md`.

### 5. Extract decisions

Reads `04-verification.md` and `04-experiments.md` only.

An issue needs a decision only when multiple reasonable fixes exist with different trade-offs, the docs do not already choose one, and the choice changes a documented rule, operator-visible behavior, interface, stored format, or the safety-vs-availability balance.

**"Why does this exist?" check:** Before recommending the removal or relaxation of any lock, guard, serialization gate, check, or workaround, verify from comments, callers, and underlying library/protocol semantics *what invariant that mechanism protects*. Any recommended option must preserve that invariant (or explicitly specify how its replacement upholds it).

For each decision write: a one-sentence statement of the choice; surrounding context & data flow today (with a Mermaid diagram when ≥ 2 actors/components interact, plus how the recommended option changes the flow); options (recommended first) with trade-offs; and impact.

**Persist:** write `05-decisions.md` (including the invariant notes); mark step 5 `complete` in `00-run.md`.

### 6. Write the review file

Assemble the review **from the artifact files** (not from memory), next to the reviewed document (or at `--out`), from [templates/review-template.md](templates/review-template.md):

1. Header: scope, date, method (which passes and tests ran), rechecked-clean list, Live/Latent legend, progress line.
2. **Domain Context Profile** (from `02-context.md`).
3. **Decisions block** at the top (from `05-decisions.md`): decisions summary table, then each decision expanded with context, diagram, options, and impact.
4. **Issues block** (from `04-verification.md`): severity-ordered summary table (`C`, `H`, `M`, `L`), fix order, then one section per issue with `Where`, `Affects`, `Flow`, `Fix` + `Test`, `Trade-offs`, and `Decision` pointer.
5. **Verification experiments** table (from `04-experiments.md`), **Coverage ledger** summary (from `03-*.md`: rows checked, rows with findings, rows `n/a`; list any remaining blanks honestly), the **`--known` table** when one was given, **Coverage map** (from `02-context.md`), and **Doc updates**.
6. Verify every internal and cross-file markdown anchor matches its heading slug.
7. Mark step 6 `complete` in `00-run.md`.

### 7. Close

Report counts by severity, verification experiment outcomes (confirmed / disproved / blocked), coverage-ledger totals and any unfilled rows, `--known` outcomes (reproduced / fixed / not reproducible / untested), fix order, open decisions as questions, any escalation to `security-audit-review`, and the work directory path (so the run can be resumed or re-rendered later). Stop here: fixes wait for decisions.

## Resolve and recheck workflows

- **Resolve:** Read the review file; take open decisions (`--decision D1=2`, `--recommended`, or ask the user — never choose silently); record taken decisions in the file first; implement in fix order (filtered by `--only`); promote each proving/edge-case test into the repo's permanent test suite and verify it fails before the fix and passes after; update each issue to Done with an `**Actual:**` paragraph naming functions and tests; update doc lines. Commit only when asked.
- **Recheck:** Re-read every open issue against current code; add a revalidation note, adjust severities, or mark done. Keep decisions in sync.

## Rules

- Stay domain-agnostic in the skill: derive every domain check from the Domain Context Profile, never from assumptions about one stack.
- Verify in source before reporting; when feasible, verify empirically with a targeted edge-case test.
- A checklist item is checked only when its grid row carries a verdict; blank rows are re-prompted, never assumed clean.
- Reference code by file and function name; line numbers move.
- Report faithfully: what ran, what passed/failed, what was blocked, and what was left uncovered.

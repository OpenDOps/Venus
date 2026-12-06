---
name: design-code-review
description: Reviews a step-by-step design plan or spec against the code that implements it. Finds the related code, maps every documented rule and test scenario to where it is implemented, then runs three roles (architect for architecture, data flow, state machines and logical gaps; security auditor for input validation, unmarshalling, OOM, poisoning, injection and inputs that wedge state; senior developer for performance, memory, locks, races and non-blocking async). Writes a review file with a decisions block at the top (summary table, options and trade-offs, context and data flow, sequence diagrams showing how each decision changes the flow) and an issues block listed by severity with fixes and tests. Use when asked to review, recheck, or audit a plan step or design doc against its implementation, and to resolve the review's decisions into fixes.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, shell, write, and edit tools; uses subagents for the three role passes when available.
metadata:
  version: "1.0"
---

# Design and code review

Review a design document against the code that implements it, from three points of view, and record the result in a review file whose decisions sit at the top. Later, take those decisions and turn them into fixes.

Read [reference.md](reference.md) for the role checklists, the severity and decision rubrics, and the house style. Write the review from [templates/review-template.md](templates/review-template.md).

## Inputs and modes

`$ARGUMENTS` names a mode. Without a mode word, a plan or design document means `review`, and an existing review file means `resolve`.

| Mode | Arguments | What it does |
| --- | --- | --- |
| `review` | `<doc-path>` `[--step <id or number>]` `[--out <file>]` `[--focus architect\|security\|performance]` | Review one step (or the whole document) against the code and write the review file. |
| `recheck` | `<review-file>` | Re-read every open issue against the current code; add a revalidation note, change severities, mark fixed issues done. |
| `resolve` | `<review-file>` `[--decision D1=2 …]` `[--recommended]` `[--only H1,M2 …]` | Take the open decisions, implement the fixes they select, add tests, update statuses and docs. |

The document should be a step-by-step plan: for each step, the rules it adds, the things it must not do, the test scenarios that accept it, and the command that runs them. When the document has no test scenarios, say so in the review and build the coverage map from the rules alone.

## Review workflow

Do the steps in order. Do not implement fixes in this mode; the output is the review file and the questions it raises.

### 1. Scope and rule inventory

1. Read the document. For a plan with several steps, use `--step`; without it, use the step the user named, or ask.
2. List every rule the step must satisfy: each Work bullet, each Do-not line, each Test scenario with its Pass text, the How command, the Exit criteria, and every section of a linked design document the step implements. Give each rule a short id (`R1`, `R2`, …).
3. Note the step's stated status and the evidence recorded for it (board or state file), without trusting it: the review re-derives what the tests prove.

### 2. Code map

1. Search the repository for what the document names: functions, tables, columns, environment variables, services, file names, test names, error strings. Start from the How command's test target and walk inward.
2. Read every related source file completely, in chunks when it is long. Never review from search excerpts alone: most gaps live in a branch three calls away from the name the document uses.
3. Record the map: one line per file saying what it owns, and the test files with the command that runs them. This goes into the review.
4. Run the How command if the environment allows it. If it cannot run (containers, hardware, credentials), the review says the suite was not re-run and relies on the recorded evidence.

### 3. Coverage map

For each Test scenario, name the test function and the rules it proves. Mark three things: rules no test proves; scenarios whose test proves less than its Pass text (it checks a log row but not the data, a state but not a duration, a single copy but not several); and tests that depend on timing (a fixed sleep, a wall clock, a race between two allowed outcomes). The coverage map goes into the review.

### 4. Three role passes

Run three passes over the same code with different checklists. They are in [reference.md](reference.md):

- **Architect.** Architecture and code layout, data flows, state machines, ownership of state, leases and fences, crash points, quorum and consistency, what grows with scale. Finds logical mistakes and gaps: rules the code breaks, cases no rule covers, rules that contradict each other once several steps run together.
- **Security lens.** The short form in [reference.md](reference.md): what enters the step's code and from whom, the guard on each input, queries and identifiers built from input, values stored once and replayed forever, inputs that can wedge a sequence number, a queue, or a retry loop, and reads and batches without a byte cap. The long checklist (every attack class, hunter and verifier briefs, scoring) lives only in [security-audit-review](../security-audit-review/reference.md). When this lens turns up more than a couple of findings, or the step changes a trust boundary (auth, fencing, parsing, transport, credentials, anything stored and replayed), do not widen the review: record the findings, mark them `escalated`, and run security-audit-review on the same target afterwards.
- **Senior developer.** Whether the logic is implemented the performant way: fewer cycles and iterations, less memory, no unnecessary locks, no races, async that does not block or wait where it could proceed, and no work on a hot path that belongs on a timer.

When subagents are available, run the three passes in parallel as separate agents. Brief each one with the document path, the step, the code map, the rule inventory, its checklist, and the finding format below. Give them the code, not any hypothesis of your own: a reviewer handed a conclusion returns it confirmed. When subagents are not available, run the passes one after another and say so in the review.

Each finding comes back as: a title; a proposed severity; when it happens (what must be true); where (file and function names, never line numbers, because lines move); the flow, as numbered steps from a starting state to the wrong outcome; a fix; its trade-offs; whether it needs a decision; and the test that would fail without the fix. Each pass also reports what it checked and found clean, so the review can say what was rechecked.

### 5. Verify and merge

1. Re-read the code for every finding and keep only those whose path you confirmed end to end. A precondition you could not confirm makes the issue Latent, with the precondition named; a path you could not confirm at all is dropped or reported as a question, never as an issue.
2. Merge duplicates across passes (the same root cause seen as a logic gap and as a race is one issue).
3. Drop what a sibling review in the same folder already tracks; link it instead.
4. Rate each issue with the severity rubric in [reference.md](reference.md) and order the list by severity.

### 6. Decisions

An issue needs a decision when more than one reasonable answer exists, the documents do not already choose one, and the choice changes a documented rule, an operator-visible behavior, an interface, a stored format, or the balance between safety and availability. Everything else gets a direct fix.

For each decision write: the question; a one-sentence statement of the choice; the surrounding context and data flow as the code has it today, with a sequence or flow diagram; the options, the recommended one first, with what each costs; how the recommended option changes the diagram; and what the choice affects (safety, availability, load, other issues). Where a needed decision is not covered by the documents, the review asks for it explicitly, in the decision and in the closing summary.

### 7. Write the review file

Write it next to the reviewed document, named `<topic>-review.md` (or `<topic>-issues.md` to match sibling files), from [templates/review-template.md](templates/review-template.md):

1. Header: scope, date, code map, method (static read, which suites ran), the Live/Latent legend, a progress line.
2. **Decisions block first**: the decisions summary table (`#`, question, options, issue it settles, status), the fix order, then each decision expanded as in step 6.
3. **Issues block**: the issues summary table (`#`, severity, issue, kind, when, decision, status), then one section per issue with its header line, where, flow, fix, trade-offs, and a pointer to its decision; then the coverage gaps and the doc updates the fixes need.
4. Stable anchors (`#h1-…`, `#d1-…`) and a back-to-summary link on every section, so the plan and sibling reviews can link in.

### 8. Close

Report the counts by severity, the fix order, and the open decisions as questions for the user. Name the escalation: when the security lens found more than a couple of issues or the step changed a trust boundary, say that security-audit-review should run on the same target next, and list the findings it should verify first. Offer to link the review from the plan step's status line, as the repo does for its earlier steps. Stop here: fixes wait for decisions.

## Order with security-audit-review

Review first, audit second. The review's rule inventory, code map, and security-lens findings are the audit's reconnaissance: its design-stated security rules become the audit's invariants, and its ledger then proves the coverage the lens only asserted. The reverse order hunts without a spec to judge findings against, and running both at once duplicates the hunters. The audit reads this review before it hunts (its Phase 0 says so) and verifies, scores, and extends the lens findings instead of rediscovering them.

## Resolve workflow

1. Read the review file. Collect the decisions and their statuses, and the issues with their status and decision pointer.
2. Take the open decisions: `--decision D1=2` sets decision D1 to its second option; `--recommended` takes the first option of every open decision; otherwise ask the user each open question, options listed with the recommended one first. Never choose silently.
3. Record the taken decisions in the file first (status taken, chosen option in bold), then change code.
4. Implement in the review's fix order, limited to `--only` when given. For each issue, apply the fix its decision selected; add or adjust a test that fails without the fix; run the narrowest command that covers the change (the step's How command, or one test) and report its real output, failures included. When the live infrastructure is not available, say the test was added but not run.
5. Update each issue: status done, and an **Actual** paragraph saying what was done, in which functions, and which tests prove it. Update the decisions table, the progress line, and every document line listed under doc updates.
6. Commit only when the user asks.

## Recheck workflow

For each open issue, re-read its path in the current code. Keep it, add a revalidation note (what changed, which path actually runs), change its severity with the reason, or mark it done when the code already fixed it. Keep the decisions block in sync.

## Rules

- Verify, do not speculate. Every issue names a reachable path with its preconditions.
- Reference code by function name and file; line numbers move.
- Each proposed fix names the test that proves it.
- Do not re-open a decision a sibling review already took; link it and build on it.
- Keep each issue section short: the flow carries the detail; the fix is a numbered list.
- Report faithfully: what ran, what did not, what is uncertain.

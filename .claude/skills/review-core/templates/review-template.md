<!--
Write the review in chunks, then merge (report.md §1a):
  review-part0.md = the title and the short "Specification audit" summary, only when the specification was audited (../spec-audit.md §10)
  review-part1.md = from here through the end of the Decisions block (first CHUNK marker below)
  review-part2.md = the Issues block: summary table, fix order, issue sections (second CHUNK marker;
                    split into review-part2a/2b by severity band when it outgrows ~250 lines)
  review-part3.md = the skill extensions and the verification material to the end
Keep each chunk to roughly ≤ 250 lines and write it from the artifacts, not from memory. Merge with
  python3 .claude/skills/review-core/scripts/merge-review.py <workdir> --out <review-file>
which also checks every anchor and removes the parts. Delete these comments and the markers from the chunks.
-->

# <Topic> review

<Only when the specification was audited (PR, diff, or `--spec-audit`), before everything else. The audit itself is in its own file; when the gate does not let the review start, none is written (../spec-audit.md §8).

## Specification audit

**Gate:** <pass | pass-with-proposals | limited | redesign-part> — <the reasons on one line>. **Problem:** <PB1 — spec `addressed`, code `solved` (E2); PB2 — spec `unclear`, code `not solved` → issue M3>. **Changes:** <n> assessed — desirable <n>, neutral <n>, conditional <n>, risky <n>, undesirable <n>. <Each `Risky` or `Undesirable` change, one line: `V3` R4 retry — **Risky**: mitigations in the report.> **Spec changes:** open <n>, approved <n>, rejected <n> — `<workdir>/06-spec-changes.md`; next: `spec-apply approve <workdir> <ids>`. **Side effects verified here:** <S1 on R9 — verified in Step 4a: <result>; or "none open">. Brief: `<workdir>/spec-brief.md`, page `<workdir>/spec-brief.html`. Report: `<workdir>/spec-report.md`.

This review checks [<doc>](<relative-path>) (<scope>) against its implementation (<YYYY-MM-DD>) using `<design-code-review-v2 | security-audit-review>`. Rule register: `.review-work/<review-stem>/01-rules.md` (levels present: <…>). Specification: <audited on YYYY-MM-DD, result … | assumed audited | audited on YYYY-MM-DD, changed since: … | limited: intent inferred from code>.

**Method.** <Design review: static read + edge-case verification tests run / suites not run; scratch proofs kept under `.review-work/<stem>/tests/`. Security review: scanners run with versions, hunter and verifier counts, local oracle tests run for confirmed findings a unit or mock test can reach, live probing not run>. <A PR whose author is not a member of the repository: its code was not run — every experiment `Blocked (untrusted author)`, confirmation did not run — | its code ran only in a container (`--run-untrusted`, or a yes to the Step 1a question).> Rechecked and found clean: <areas verified clean>. <Sibling-review linking note or "Blind run: sibling reviews were not read.">

**Code map.**

| File | Owns |
| --- | --- |
| [<file>](<relative-path>) | <functions / responsibility> |

Code is referenced by file and function name, because line numbers move. **Live** issues happen under current defaults; **Latent** issues name their precondition. "Usually" or "rare" does not make a shown production path Latent.

**Progress (<YYYY-MM-DD>).** Open: C1–C…, H1–H…, M1–M…, L1–L…. Open decisions: D1–D…. Verification experiments: <confirmed> confirmed, <disproved> disproved, <blocked> blocked.

**Status colors.** Every status in this file carries a marker: 🟢 finished — an issue `Done`, `Accepted` or `Overstated`, a decision `Taken` or `Closed`; 🟡 in hand or waiting on a choice — an issue `In progress`, `Testing`, `Paused` or `Blocked`, a decision `Open` or `Taken in part`; 🔴 to do — an issue `Open`. The review skills write the markers when the review is assembled; `implement-fixes`, `spec-sync` and anyone who takes a decision by hand keep them current (`status-colors.py <review-file>` corrects them all; `--check` verifies).

## Context

One of the two, from `02-context.md`. A design review writes the Domain Context Profile; a security review writes the attack surface instead: components and processes, what each reads and writes, every trust boundary with its entry points, the assets, the existing controls, and the data flow as a Mermaid diagram (sources → parsers → stores → sinks, boundary crossings marked).

### Domain context profile

| Dimension | Derived from doc & code |
| --- | --- |
| **System archetype** | <e.g., distributed store, worker queue, RPC server, UI client> |
| **Unit of work & scarce resources** | <primary unit; scarce resources; what grows without bound> |
| **Trust boundaries & actors** | <every input producer and entry boundary> |
| **Dev-vs-production delta** | <local/test assumptions vs. real deployment conditions> |
| **Stateful entities & knobs** | <state machines, persistent stores, tunable limits/timeouts> |
| **Calling framework & call order** | <each framework that calls the code: entry, call order, locks held, inline or async; or none> |

## Decisions

Decisions to make before implementing the fixes that depend on them. All open decisions list the recommended option first. Rule register: `.review-work/<review-stem>/01-rules.md` (levels present: <design, subplan, plan, readme>). Verdicts follow the decision gate (the skill's `decision-gate.md`, criteria C1–C7): `auto-takeable` decisions are already taken with the recommended option, and their document edits are proposed by spec sync as `SD` rows of `06-spec-changes.md` (landed only by `spec-apply apply`); `needs-human` ones wait for a choice. Both matrices are in `.review-work/<review-stem>/05-decisions.md`.

| # | Question | Options | Issue | Verdict | Status |
| --- | --- | --- | --- | --- | --- |
| [D1](#d1-<slug>) | <Decision question?> | <Recommended option> (recommended) · <Alternative option> | [C1](#c1-<slug>) | auto-takeable | 🟢 Taken (auto), option A, <YYYY-MM-DD> |
| [D2](#d2-<slug>) | <Decision question?> | <Recommended option> (recommended) · <Alternative option> | [M3](#m3-<slug>) | needs-human (C1: amends R9) | 🟡 Open |

### D1. <Decision title>

**In one sentence.** <What we are choosing and what it replaces.>

**Surrounding context & data flow.** <Explain the interacting mechanisms and exact flow today.>

```mermaid
sequenceDiagram
    participant A as <Actor A>
    participant B as <Actor B>
    Note over A,B: Today: <failing flow>
    A->>B: <step>
    Note over A,B: Recommended: <fixed flow>
```

**Options.**

- **<Recommended option> (recommended).** <Why it fits and what it costs.>
- **<Alternative option>.** <Trade-off and what it leaves open.>

**What each option touches.** <o1 (recommended)>: <restores R3, strengthens R4; amends nothing>. <o2>: <amends R9 (level 1); contradicts nothing / pre-empts nothing>. <One entry per option; name every rule or decision it contradicts, conflicts with, or pre-empts, or write "nothing".>

**Impact.** <Effect on safety, availability, performance/load, other issues, and what stays unchanged.>

**Auto-take verdict:** <auto-takeable | needs-human (Cn)> — <one-line why: which rules the recommended option restores, strengthens, adds, or amends; which decision it would conflict with or pre-empt>. Evidence: <rule ids from the register, experiment ids>. Amendments: <lower-level lines to amend, each with the level-1 rule it already contradicted; or none>.

---

<!-- CHUNK 1 ENDS — review-part1.md stops here. review-part2.md starts at "## Issues". -->

## Issues

Ordered by severity. Role tags: `Architect`, `Security`, `Performance`, `Cross-role`.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-<slug>) | Critical | <Short issue title> | Cross-role / Correctness | Live | [D1](#d1-<slug>) | 🔴 Open |
| [H1](#h1-<slug>) | High | <Short issue title> | Architect / Scale | Live | — | 🔴 Open |
| [M1](#m1-<slug>) | Medium | <Short issue title> | Security / Input | Latent (<precondition>) | — | 🔴 Open |
| [L1](#l1-<slug>) | Low | <Short issue title> | Performance | Live | — | 🔴 Open |
| [L2](#l2-<slug>) | Low | <Short issue title> | Architect / Reuse | Latent (next edit to either copy) | — | 🔴 Open |

### Manual checks

<Only when `04-stored-values.md` has them; copy its table. A person answers each once, and the answer closes or re-rates every issue that waits for it.>

| Check | Question | Where to look | Who can answer | Waits for it |
| --- | --- | --- | --- | --- |
| MC1 | <Is any data stored by `<build>` still kept, and will this change read it?> | <table or host> | <who> | [L3](#l3-<slug>) |

### Rebase notes

<Only when the target branch is newer than the reviewed base and conflicts with the change. One line each: what collides, in which files, what the author must change. These are not issues.>

## Fix order

1. **C1.** <Why first.>
2. **H1.** <Why next.>
3. **M1**, **L1.** <Remaining order and dependencies.>

The order is the reviewer's, by risk and dependency. It is the tie-break between fixes that are ready together and the baseline of the schedule `implement-fixes` computes from the code; it is not the order the fixes run in. An item in hand or finished carries the same marker on its dated marker: 🟡 `**In progress** since YYYY-MM-DD`, 🟡 `**Testing** since YYYY-MM-DD`, 🟢 `**Done on YYYY-MM-DD** (commit `<sha>`)`, 🟢 `**Overstated on YYYY-MM-DD** (<the reason>)`.

---

## C1. <Issue title>

**Severity:** Critical. **Role:** Cross-role. **When:** Live. **Status:** 🔴 Open. [Back to summary](#<topic>-review)

**Where:** [<spec section>](<relative-path>) (<quoted rule>); rules <R7>, <R12> from the register. Code: `<fn_a>`, `<fn_b>` in [<file>](<relative-path>). <A reuse issue lists every copy here, each tagged `delegates` or `independent`, and names the one implementation or says there is none.>

**Reach.** <The production callers and the tests that reach the code the fix changes. When a framework calls that code, name the framework sequence that reaches the defect, with the framework steps in order. A production path, or a test path, keeps the issue eligible. Test hardening and test fixes stay eligible when a test reaches the code. When the finding depends on a stored value, Reach follows the reachable stored value rule in oracle.md §2a: name the writer, the code that writes the value, and the source showing that this writer runs, or has run, against a store the reviewed code reads. A scratch test that changes that value does not make the finding reachable. The status follows that rule. When neither a production path nor a test reaches it, the status is `Overstated` and this line names the callers and tests that were checked.>

**Fix cost.** <The new branches, state, locks, helpers and error paths the fix would add, against those already in the functions named in Where. A performance win is named only with a measurement. When the win is small and the complexity at least doubles, the status is `Overstated` and this line holds both counts.>

**Barrier.** <A reuse issue only; delete the line otherwise.> Copies differ: <yes | no>. Keeps them apart: <none | `<symbol>` is unexported, import allowed; source `<file>::<symbol>`>. Drift caught: <yes, `<TestA>` (our copy, by mutation), `<TestB>` (runs both) | no | blocked (<why>)>.

**Affects.** <What breaks for users, operators, durability, or availability.>

**Flow.**

1. <Starting state.>
2. <Trigger or input.>
3. <Intermediate step / interaction.>
4. <Wrong outcome.>

```mermaid
sequenceDiagram
    participant A as <Actor A>
    participant B as <Actor B>
    A->>B: <failing sequence>
```

**Fix.**

1. <Concrete change 1.>
2. <Concrete change 2.>
3. **Test:** kind `<negative|pin|measure|blocked|none>`, level `<unit|framework>` for a negative test. Input: `<the input that hits the defect>`. Assertion: `<what fails on the reviewed code>`. Observed: `<exact failure, or blocked with the missing harness>` (experiment E1). Scratch proof: `.review-work/<stem>/tests/<issue-id>/` when one ran. After the fix: `<the post-fix expectation>`.

**Trade-offs.** <Cost or edge case of the fix.>

**Decision:** [D1. <Decision title>](#d1-<slug>).

---

<!-- CHUNK 2 ENDS — review-part2.md (or 2a/2b) stops here. review-part3.md starts at "## <Skill extensions>". -->

## <Skill extensions>

Between the issues and the verification material, the sections a skill adds: a design review its **Cross-role failure chains** (each chain verified in source, the linked issues carry the fix); a security review its **Needs validation** (candidates without a severity, and what blocks each), **Rejected** (one line each, with the reason), and **Coverage ledger** (per trust boundary × attack class: status, who covered it, the register rules it protects). `findings.json`, when written, is the machine-readable twin of the issues block.

## Verification experiments

A design review: edge-case tests derived from the Domain Context Profile and executed during the review to confirm or disprove hypotheses. Scratch proofs stay under `.review-work/<stem>/tests/<issue-id>/`; the checkout is not edited. A security review: the static pass (scanner, rules, hits triaged into true positives, false positives, needs-validation) and the local oracle tests of Phase 3b; live probing is a standing gap.

| # | Target / Issue | Edge-case test | Outcome | Observed result |
| --- | --- | --- | --- | --- |
| E1 | C1 | <Minimal input / scenario tested>; scratch proof `tests/C1/` | Confirmed / Disproved / Blocked | <Exact observed failure, pass reason, or blocker> |
| E2 | L2 | Pin experiment, mutation worktree at base `<sha>`: <one-line mutation — file, function, old → new>; `<command>` | Confirmed | Unpinned: no test failed under the mutation; the fix leaves a pin test |

<One line after the table when pin experiments ran: the mutation worktree was removed (or kept by `--keep-tests` at `<path>`); the checkout was not edited.>

## Coverage map

| Documented scenario / rule | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| <Scenario or rule> | `<test_fn>` | <What it checks> | <the production inputs and entry the listed tests never send; — only when every named input of the rule is sent through the production entry> |

## Doc updates

- [<doc>](<relative-path>): <Line or section to align once fixes land.>

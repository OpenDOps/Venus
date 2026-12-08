# <Topic> review

This review checks [<doc>](<relative-path>) (<scope>) against its implementation (<YYYY-MM-DD>) using `<design-code-review-v2 | security-audit-review>`. Rule register: `.review-work/<review-stem>/01-rules.md` (levels present: <…>).

**Method.** <Design review: static read + edge-case verification tests run / suites not run. Security review: scanners run with versions, hunter and verifier counts, what was not covered (dynamic testing is a standing gap)>. Rechecked and found clean: <areas verified clean>. <Sibling-review linking note or "Blind run: sibling reviews were not read.">

**Code map.**

| File | Owns |
| --- | --- |
| [<file>](<relative-path>) | <functions / responsibility> |

Code is referenced by file and function name, because line numbers move. **Live** issues happen under current defaults; **Latent** issues name their precondition.

**Progress (<YYYY-MM-DD>).** Open: C1–C…, H1–H…, M1–M…, L1–L…. Open decisions: D1–D…. Verification experiments: <confirmed> confirmed, <disproved> disproved, <blocked> blocked.

**Status colors.** Every status in this file carries a marker: 🟢 finished — an issue `Done` or `Accepted`, a decision `Taken` or `Closed`; 🟡 in hand or waiting on a choice — an issue `In progress`, `Testing` or `Blocked`, a decision `Open` or `Taken in part`; 🔴 to do — an issue `Open`. The review skills write the markers when the review is assembled; `implement-fixes`, `spec-sync` and anyone who takes a decision by hand keep them current (`status-colors.py <review-file>` corrects them all; `--check` verifies).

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

## Decisions

Decisions to make before implementing the fixes that depend on them. All open decisions list the recommended option first. Rule register: `.review-work/<review-stem>/01-rules.md` (levels present: <design, subplan, plan, readme>). Verdicts follow the decision gate (the skill's `decision-gate.md`, criteria C1–C7): `auto-takeable` decisions are taken with the recommended option in `resolve`; `needs-human` ones wait for a choice. Both matrices are in `.review-work/<review-stem>/05-decisions.md`.

| # | Question | Options | Issue | Verdict | Status |
| --- | --- | --- | --- | --- | --- |
| [D1](#d1-<slug>) | <Decision question?> | <Recommended option> (recommended) · <Alternative option> | [C1](#c1-<slug>) | auto-takeable | 🟡 Open |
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

## Issues

Ordered by severity. Role tags: `Architect`, `Security`, `Performance`, `Cross-role`.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-<slug>) | Critical | <Short issue title> | Cross-role / Correctness | Live | [D1](#d1-<slug>) | 🔴 Open |
| [H1](#h1-<slug>) | High | <Short issue title> | Architect / Scale | Live | — | 🔴 Open |
| [M1](#m1-<slug>) | Medium | <Short issue title> | Security / Input | Latent (<precondition>) | — | 🔴 Open |
| [L1](#l1-<slug>) | Low | <Short issue title> | Performance | Live | — | 🔴 Open |

## Fix order

1. **C1.** <Why first.>
2. **H1.** <Why next.>
3. **M1**, **L1.** <Remaining order and dependencies.>

The order is the reviewer's, by risk and dependency. It is the tie-break between fixes that are ready together and the baseline of the schedule `implement-fixes` computes from the code; it is not the order the fixes run in. An item in hand or finished carries the same marker on its dated marker: 🟡 `**In progress** since YYYY-MM-DD`, 🟡 `**Testing** since YYYY-MM-DD`, 🟢 `**Done on YYYY-MM-DD** (commit `<sha>`)`.

---

## C1. <Issue title>

**Severity:** Critical. **Role:** Cross-role. **When:** Live. **Status:** 🔴 Open. [Back to summary](#<topic>-review)

**Where:** [<spec section>](<relative-path>) (<quoted rule>); rules <R7>, <R12> from the register. Code: `<fn_a>`, `<fn_b>` in [<file>](<relative-path>).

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
3. **Test:** <Proving test (or experiment E1) and assertion that fails without the fix.>

**Trade-offs.** <Cost or edge case of the fix.>

**Decision:** [D1. <Decision title>](#d1-<slug>).

---

## <Skill extensions>

Between the issues and the verification material, the sections a skill adds: a design review its **Cross-role failure chains** (each chain verified in source, the linked issues carry the fix); a security review its **Needs validation** (candidates without a severity, and what blocks each), **Rejected** (one line each, with the reason), and **Coverage ledger** (per trust boundary × attack class: status, who covered it, the register rules it protects). `findings.json`, when written, is the machine-readable twin of the issues block.

## Verification experiments

A design review: edge-case tests derived from the Domain Context Profile and executed during the review to confirm or disprove hypotheses (scratch tests removed after running unless `--keep-tests`). A security review: the static pass (scanner, rules, hits triaged into true positives, false positives, needs-validation).

| # | Target / Issue | Edge-case test | Outcome | Observed result |
| --- | --- | --- | --- | --- |
| E1 | C1 | <Minimal input / scenario tested> | Confirmed / Disproved / Blocked | <Exact observed failure, pass reason, or blocker> |

## Coverage map

| Documented scenario / rule | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| <Scenario or rule> | `<test_fn>` | <What it checks> | <What it misses or races on> |

## Doc updates

- [<doc>](<relative-path>): <Line or section to align once fixes land.>

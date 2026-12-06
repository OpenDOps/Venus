# <Topic> review

This review checks [<doc>](<relative-path>) (<scope>) against its implementation (<YYYY-MM-DD>) using `design-code-review-v2`.

**Method.** <Static read + edge-case verification tests run / suites not run>. Rechecked and found clean: <areas verified clean>. <Sibling-review linking note or "Blind run: sibling reviews were not read.">

**Code map.**

| File | Owns |
| --- | --- |
| [<file>](<relative-path>) | <functions / responsibility> |

Code is referenced by file and function name, because line numbers move. **Live** issues happen under current defaults; **Latent** issues name their precondition.

**Progress (<YYYY-MM-DD>).** Open: C1–C…, H1–H…, M1–M…, L1–L…. Open decisions: D1–D…. Verification experiments: <confirmed> confirmed, <disproved> disproved, <blocked> blocked.

## Domain context profile

| Dimension | Derived from doc & code |
| --- | --- |
| **System archetype** | <e.g., distributed store, worker queue, RPC server, UI client> |
| **Unit of work & scarce resources** | <primary unit; scarce resources; what grows without bound> |
| **Trust boundaries & actors** | <every input producer and entry boundary> |
| **Dev-vs-production delta** | <local/test assumptions vs. real deployment conditions> |
| **Stateful entities & knobs** | <state machines, persistent stores, tunable limits/timeouts> |

## Decisions

Decisions to make before implementing the fixes that depend on them. All open decisions list the recommended option first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-<slug>) | <Decision question?> | <Recommended option> (recommended) · <Alternative option> | [C1](#c1-<slug>) | Open |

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

**Impact.** <Effect on safety, availability, performance/load, other issues, and what stays unchanged.>

---

## Issues

Ordered by severity. Role tags: `Architect`, `Security`, `Performance`, `Cross-role`.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-<slug>) | Critical | <Short issue title> | Cross-role / Correctness | Live | [D1](#d1-<slug>) | Open |
| [H1](#h1-<slug>) | High | <Short issue title> | Architect / Scale | Live | — | Open |
| [M1](#m1-<slug>) | Medium | <Short issue title> | Security / Input | Latent (<precondition>) | — | Open |
| [L1](#l1-<slug>) | Low | <Short issue title> | Performance | Live | — | Open |

## Fix order

1. **C1.** <Why first.>
2. **H1.** <Why next.>
3. **M1**, **L1.** <Remaining order and dependencies.>

---

## C1. <Issue title>

**Severity:** Critical. **Role:** Cross-role. **When:** Live. **Status:** Open. [Back to summary](#<topic>-review)

**Where:** [<spec section>](<relative-path>) (<quoted rule>). Code: `<fn_a>`, `<fn_b>` in [<file>](<relative-path>).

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

## Verification experiments

Edge-case tests derived from the Domain Context Profile and executed during the review to confirm or disprove hypotheses (scratch tests removed after running unless `--keep-tests`).

| # | Target / Issue | Edge-case test | Outcome | Observed result |
| --- | --- | --- | --- | --- |
| E1 | C1 | <Minimal input / scenario tested> | Confirmed / Disproved / Blocked | <Exact observed failure, pass reason, or blocker> |

## Coverage map

| Documented scenario / rule | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| <Scenario or rule> | `<test_fn>` | <What it checks> | <What it misses or races on> |

## Doc updates

- [<doc>](<relative-path>): <Line or section to align once fixes land.>

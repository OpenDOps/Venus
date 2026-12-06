# <Topic> review

This review checks [plan.md](./plan.md#<step-anchor>) (<step-title>) against its implementation (<YYYY-MM-DD>). Design rules: [<design-doc>](<relative-path>).

**Method.** <Static read / Ran `<how-command>` (outcome)>. Rechecked and found clean: <short list of areas verified clean>. Issues already tracked in sibling reviews are linked, not repeated.

**Code map.**

| File | Owns |
| --- | --- |
| [<file>](<relative-path>) | <functions / responsibility> |

**Test suite.** `<how-command>` — <pass/not run>. **Live** issues happen under current defaults; **Latent** issues name their precondition.

**Progress (<YYYY-MM-DD>).** Open: C1, H1–H…, M1–M…, L1–L…. Open decisions: D1–D….

## Decisions

Decisions to make before implementing the fixes that depend on them. All open decisions list the recommended option first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-<slug>) | <Decision question?> | <Recommended option> (recommended) · <Alternative option> | [C1](#c1-<slug>) | Open |

### D1. <Decision title>

**In one sentence.** <What we are choosing and what it replaces.>

**Surrounding context & data flow.** <Explain the surrounding mechanisms, ownership, and exact data flow today.>

```mermaid
sequenceDiagram
    participant A as <Actor A>
    participant B as <Actor B>
    Note over A,B: Today: <broken flow>
    A->>B: <step>
    Note over A,B: Recommended: <fixed flow>
```

**Options.**

- **<Recommended option> (recommended).** <Why it fits, what it costs.>
- **<Alternative option>.** <Simpler/different trade-off, and what it leaves open.>

**Impact.** <Effect on safety, availability, performance/load, other issues, and what stays unchanged.>

---

## Issues

Ordered by severity. Role tags: `Architect`, `Security`, `Performance`.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-<slug>) | Critical | <Short issue title> | Architect / Correctness | Live | [D1](#d1-<slug>) | Open |
| [H1](#h1-<slug>) | High | <Short issue title> | Performance / Async | Live | — | Open |
| [M1](#m1-<slug>) | Medium | <Short issue title> | Security / Input | Latent (<precondition>) | — | Open |
| [L1](#l1-<slug>) | Low | <Short issue title> | Coverage | Live | — | Open |

## Fix order

1. **C1.** <Why first.>
2. **H1.** <Why next.>
3. **M1**, **L1.** <Remaining order and dependencies.>

---

## C1. <Issue title>

**Severity:** Critical. **Role:** Architect. **When:** Live. **Status:** Open. [Back to summary](#<topic>-review)

**Where:** [<spec section>](<relative-path>) (<quoted rule>). Code: `<fn_a>`, `<fn_b>` in [<file>](<relative-path>).

**Affects.** <What breaks for users, operators, data durability, or cluster availability.>

**Flow.**

1. <Starting state.>
2. <Trigger or input.>
3. <Intermediate transition / lock / message.>
4. <Wrong outcome.>

```mermaid
sequenceDiagram
    participant A as <Actor A>
    participant B as <Actor B>
    A->>B: <failing sequence>
```

**Fix.**

1. <Concrete code change 1.>
2. <Concrete code change 2.>
3. **Test:** <Test name and assertion that fails without the fix.>

**Trade-offs.** <Cost or edge case of the fix.>

**Decision:** [D1. <Decision title>](#d1-<slug>).

---

## H1. <Issue title>

**Severity:** High. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#<topic>-review)

**Where:** Code: `<fn>` in [<file>](<relative-path>).

**Affects.** <Latency, memory, lock contention, or throughput impact.>

**Flow.**

1. <Step 1.>
2. <Step 2.>

**Fix.**

1. <Concrete change.>
2. **Test:** <Test or benchmark that proves the fix.>

**Trade-offs.** <Any trade-off, or "None.">

---

## Coverage map

| Plan scenario | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| <Scenario name> | `<test_fn>` | <What it checks> | <What it misses or races on> |

## Doc updates

- [<doc>](<relative-path>): <Line or section to align once fixes land.>

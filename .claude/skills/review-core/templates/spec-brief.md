<!--
step:    1h, refreshed in step 6
role:    parent
status:  complete
date:    <YYYY-MM-DD HH:MM>
inputs:  00-change.md, 01-spec-problem.md, 01-spec-alternatives.md, 01-spec-gate.md; after the review also 04-verification.md, 04-experiments.md
-->
Write <workdir>/spec-brief.md from the artifacts, as spec-audit.md §11 says. Delete these comments.
- The reader has not read the audit. Plain sentences; explain a term at first use; no ids of the audit or the review (rule, matrix, finding, issue, solution ids).
- Every table row is copied from `spec-gate.py <workdir> scores`. Never type a score that the script did not print.
- After the verdict, list every row of the script's *Higher benefit* table, in that order. If the table says none, say that no alternative has a higher Benefit.
- A Benefit that is higher than the landed design of that table is marked 🟢. Mark only Benefit, and only when it is higher.
- A solution is: title, table, description. The scores come before the text.
- Alternatives: only the rows the script marks `yes` under "in the brief", at most 3, in its order. Never list the change's own design as an alternative. Never mention a dropped or weak one. A part alternative with a higher Benefit still appears in the opening list even when it is not a shown whole-change row.
- Each alternative is compared with the change completely landed, never with the current head.
- When an alternative's Overall or Benefit is higher than the landed change, the description says how Benefit and Risk were estimated, what is better, what is worse, and the exact risks. Name the leftover path, the accepted input, or the failure that earned each partial score that differs.
- After the PR design, one subsection per part: the verdict the scores give, what should hold, and what could be better. The scores of a part come from `spec-gate.py <workdir> scores`.
- After the review, the leftover list and the hold steps name every open measured leftover in `04-verification.md`, including a later writer that can drop a stored field.

# <Change>: brief

<One paragraph: what this file is about, with links to the change and the problem, and the names of the evidence files: `spec-report.md`, and `review.md` once it exists.>

**Verdict.** <take | hold | not needed | choose alternative <n>>. <Two to four sentences: is the problem real, is the design right, what has to happen next.> <Before the experiments ran: "Scores marked (estimate) rest on reading, not on a measurement.">

**Higher benefit.** <None. No alternative has a higher Benefit than the landed design. | One bullet per *Higher benefit* row: 🟢 the alternative in one line, Benefit <n> against <landed n>.>

---

## 1. What problem is being solved

### The bug

<What the code does today and why it is wrong. For a feature: what cannot be done today, and who needs it.>

### How the bad state is reached

1. <The first step, by whoever can start it.>
2. <Each next step, naming the function that runs.>
3. <The harm.>

<The measurements, each with its source: the issue, the advisory, or this review.>

### Is it important?

<Yes or no first. Then who is affected, how badly, what is not affected, and whether it is live. Name a source that could not be read.>

---

## 2. How the implementation solves it

Benefit and Risk are 0–10, Complexity is 1–5 and is not part of Overall. Higher benefit and overall are better; higher risk and complexity are worse.

**Overall** = (Benefit + (10 − Risk)) / 2.

### The PR design

| | Overall | Benefit | Risk | Complexity |
| --- | --- | --- | --- | --- |
| PR completely landed | **<n>** | <n> | <n> | <n> / 5 |
| Current PR | **<n>** | <n> | <n> | <n> / 5 |

<The second row only when the current head differs from the landed change. Then say in one sentence what is missing from the head.>

<How the design works. What was confirmed, with the measurement. What this head does not ship. What is left over after it lands: every open measured leftover, including a later writer that can drop a stored field. One sentence for each side of the score: what earned the benefit, what costs the risk.>

### Parts of the change

#### <The part in one line>

| | Overall | Benefit | Risk | Complexity |
| --- | --- | --- | --- | --- |
| This part, completely landed | **<n>** | <n> | <n> | <n> / 5 |
| Best alternative for this part | **<n>** | <🟢 n if higher, else n> | <n> | <n> / 5 |

<The verdict in plain words: should hold, holds once finished, could be better, or not needed. The clauses it must keep true. When the verdict is consider or replace: how Benefit and Risk were estimated, what is better, what is worse, and the exact risks.>

### Alternatives, most preferable first

#### 1. <The alternative in one line>

| | Overall | Benefit | Risk | Complexity |
| --- | --- | --- | --- | --- |
| This alternative | **<n>** | <🟢 n if higher, else n> | <n> | <n> / 5 |
| PR completely landed | **<n>** | <n> | <n> | <n> / 5 |

<What it does differently. Every rule or accepted input it would change.>

<When Overall or Benefit is higher than the landed change, these five parts are required:>

**How Benefit was estimated.** <The partial scores `solved`, `coverage` and `completeness` for this alternative and for the landed change. Name the path or leftover that earned each difference.>

**How Risk was estimated.** <The partial scores `compatibility`, `regression` and `rollout` for this alternative and for the landed change. Name the failure, caller, or upgrade step that earned each difference.>

**What is better than the landed change.** <The concrete behaviour the landed change still misses, or the leftover it still leaves.>

**What is worse than the landed change.** <The concrete behaviour, dependency, or leftover this alternative adds.>

**Risks.**
- <One exact risk: what can fail, on which path, and what the user or the hosts then see.>

<Why it ranks above or below the landed PR, by the partial scores that differ. "**Preferable to the PR.**" in front when Benefit is at least 1 above.>

<No alternative to show: one sentence instead of this section: where alternatives were looked for, and that none came close.>

---

## 3. Conclusion

**<The problem is real | is not shown>.** <One or two sentences.>

**<This design is the right one | another design is better>.** <The two Benefit scores compared, then the Overall scores.>

**<Take | Hold | Do not take>.** <Why, for the current head.>

<The numbered steps to land it. After the review, include every open measured leftover, including a later writer that can drop a stored field. After a `redesign` gate: the question for the person, switch to alternative <n> or keep the PR design, and what each choice leads to. After a `redesign-part` gate: one question per replaced part, switch that part or keep it.>

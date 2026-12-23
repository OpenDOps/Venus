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
- A solution is: title, table, description. The scores come before the text.
- Alternatives: only the rows the script marks `yes` under "in the brief", at most 3, in its order. Never list the change's own design as an alternative. Never mention a dropped or weak one.
- Each alternative is compared with the change completely landed, never with the current head.
- No section that scores the parts of the change one by one.

# <Change>: brief

<One paragraph: what this file is about, with links to the change and the problem, and the names of the evidence files: `spec-report.md`, and `review.md` once it exists.>

**Verdict.** <take | hold | not needed | choose alternative <n>>. <Two to four sentences: is the problem real, is the design right, what has to happen next.> <Before the experiments ran: "Scores marked (estimate) rest on reading, not on a measurement.">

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

<How the design works. What was confirmed, with the measurement. What this head does not ship. What is left over after it lands. One sentence for each side of the score: what earned the benefit, what costs the risk.>

### Alternatives, most preferable first

#### 1. <The alternative in one line>

| | Overall | Benefit | Risk | Complexity |
| --- | --- | --- | --- | --- |
| This alternative | **<n>** | <n> | <n> | <n> / 5 |
| PR completely landed | **<n>** | <n> | <n> | <n> / 5 |

<What it does differently. Every rule or accepted input it would change. Why it ranks above or below the landed PR, by the partial scores that differ. "**Preferable to the PR.**" in front when it scores at least 1 above.>

<No alternative to show: one sentence instead of this section: where alternatives were looked for, and that none came close.>

---

## 3. Conclusion

**<The problem is real | is not shown>.** <One or two sentences.>

**<This design is the right one | another design is better>.** <The two overall scores compared.>

**<Take | Hold | Do not take>.** <Why, for the current head.>

<The numbered steps to land it. After a `redesign` gate: the question for the person, switch to alternative <n> or keep the PR design, and what each choice leads to.>

<!--
step:    1h
role:    parent
status:  complete
date:    <YYYY-MM-DD HH:MM>
inputs:  00-change.md, 01-spec-sources.md, 01-spec-inventory.md, 01-spec-matrix.md, 01-spec-findings.md, 01-spec-proposed.md, 01-spec-gate.md
-->
Write the specification report from the artifacts, not from memory (spec-audit.md §10), in one file:
<workdir>/spec-report.md for a PR or a diff, <document-stem>-spec-audit.md beside the document in `docs` mode.
The review file carries only a short summary that links here (templates/review-template.md, "Specification audit").
Delete these comments. Run status-colors.py on the report: the SD table carries the markers.

# Specification audit: <PR title | branch | document> 

<One line: what the change is, `base → head` (or the document set in `docs` mode), the author and their membership, the mode.>

**Gate:** <pass | pass-with-proposals | limited | stop> — <the reasons on one line>. **Changes:** <n> assessed — desirable <n>, neutral <n>, conditional <n>, risky <n>, undesirable <n>. <Risky and undesirable changes named here, one line each.> **Report used by:** <review paths, or "no review yet">.

## Specification changes

| # | Document / section | Change | Before → after | Declared in |
| --- | --- | --- | --- | --- |
| I1 | <doc § section> | added / edited / removed / moved | "<before>" → "<after>" | <description, issue, commit, dated note, or —> |

<Or the one sentence: no document changed.>

## Specification divergence

| # | Rule | Sources that disagree | Relation | Touched by the code | Important | What follows |
| --- | --- | --- | --- | --- | --- | --- |
| V1 | R4 <short rule> | S1 "<quote>" / S4 "<quote>" | contradicts / amends / stale / undecidable / adds (inferred) | `<file::fn>` or — | yes / no | <question, proposal, or note> |

<Coverage rows that are not `covered` or `n/a`; then the findings on logic, completeness and damage to the original (F1, …). State how many rows were left out as `same` or `covered`.>

## Change conclusions

| Change | Rule | Problem | Benefit | Risk | Side effects | Conclusion | What follows |
| --- | --- | --- | --- | --- | --- | --- | --- |
| V1 | R4 <short rule> | <the problem and where it is named, or —> | shown / claimed / none | high / low | S1 (open), S2 | **Risky** | you decide; mitigations are listed |

**Side effects.** Open ones first.

| # | Change | Affects | What changes | Status | Closes when |
| --- | --- | --- | --- | --- | --- |
| S1 | V1 | R9 <or component, or user class> | <what is different for it> | check in code | <the verification that closes it, or the question, or — for safe> |

## Proposed specification updates

Patch: `<workdir>/01-spec-proposed.patch` (`git apply -p2`). Not applied to the reviewed branch. <In `docs` mode: the decisions below are applied to the documents by spec sync.>

| # | Document / section | Proposed text | Why (row) | Basis | Assessment |
| --- | --- | --- | --- | --- | --- |
| P1 | <doc § section> | <the sentence in the document's own words; `(unconfirmed)` when inferred> | V1 / F2 / K3 | stated / inferred | <conclusion, or "same as V1"> |

<An `Undesirable` change has its alternative written here, as its own P row.>

## Specification decisions

Each addition is gated by A1–A5 (decision-gate.md §9): it only adds; it contradicts no rule, decision or other addition; it changes no security rule, architecture or interface; it is low risk with no open side effect; a source states it — or it is read from the code and taken as `unconfirmed`.

| # | Addition | A1 | A2 | A3 | A4 | A5 | Verdict | Status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| [SD1](#sd1-<slug>) | <P1: one line> | yes | yes | yes | yes | yes — <source> | auto-takeable | 🟢 Taken (auto), <YYYY-MM-DD> |
| [SD2](#sd2-<slug>) | <P2: one line> | yes | yes | yes | yes | no — inferred | auto-takeable, unconfirmed | 🟢 Taken (auto), unconfirmed, <YYYY-MM-DD> |
| [SD3](#sd3-<slug>) | <P3: one line> | yes | **no** — R2 design | — | — | yes — description | needs-human (A2) | 🟡 Open |

### SD1. <The addition in one sentence>

<Where it lands (document, section); the rule it sits beside; the rows it rests on; for a `needs-human` verdict, the rule or addition that makes it a choice.>

## Specification gate

**Result:** <pass | pass-with-proposals | limited | stop>. <The reasons.> Unread sources: <P-ids, or none>.

**Questions for the author.** <One per stopping row: the two quotes, what each would mean for the code, the answer that settles it. Or "None".>

## Used by

| Review | Path | Skill |
| --- | --- | --- |
| <topic>-review.md | `<path>` | design-code-review-v2 |

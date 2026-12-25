<!--
step:    1h
role:    parent
status:  complete
date:    <YYYY-MM-DD HH:MM>
inputs:  00-change.md, 01-spec-sources.md, 01-spec-problem.md, 01-spec-inventory.md, 01-spec-matrix.md, 01-spec-findings.md, 06-spec-changes.md, 01-spec-gate.md
-->
Write the specification report from the artifacts, not from memory (spec-audit.md §10), in one file:
<workdir>/spec-report.md, in every mode. It is the evidence by id; the readable file is spec-brief.md (templates/spec-brief.md).
The review file carries only a short summary that links here (templates/review-template.md, "Specification audit").
Delete these comments. Run status-colors.py on the report: the SD table and the approval table carry the markers.

# Specification audit: <PR title | branch | document> 

<One line: what the change is, `base → head` (or the document set in `docs` mode), the author and their membership, whether the change is `private`, the mode.>

**Gate:** <pass | pass-with-proposals | limited | redesign-part | redesign | stop> — <the reasons on one line>. **Problem:** <PB1 spec `addressed` / code `solved`; PB2 spec `partly` / code `pending (review)`>. **Changes:** <n> assessed — desirable <n>, neutral <n>, conditional <n>, risky <n>, undesirable <n>. <Risky and undesirable changes named here, one line each.> **Spec changes:** open <n>, approved <n>, rejected <n>, applied <n> (`06-spec-changes.md`, branch `spec/…`). **Report used by:** <review paths, or "no review yet">.

## Problem scope

| # | Problem | Source | Trigger | Expected after | Spec verdict | Code verdict | Evidence |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PB1 | <the problem, in the source's words> | <issue #12 / GHSA-… / description, 2nd paragraph / commits> | <when it happens> | <what must hold once the change lands; an `acceptance` rule, R<n>> | addressed / partly / not addressed / unclear | solved / partly / not solved / pending (<step>) / not verified (<why>) | <test, measurement, or —> |

<`none stated` when no source names a problem — then the question for the author. A `partly`, `not addressed` or `unclear` verdict, and a `not solved` one, are named in the header.>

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
| S1 | V1 | R9 <or component, or user class> | <what is different for it> | check in code | <the verification that closed it, or the question, or — for safe> |

## Proposed specification updates

Spec worktree `<workdir>/spec-wt/` on branch `spec/<name>`; every row is one commit. Patch: `<workdir>/01-spec-approved.patch` once `spec-apply build` ran; not applied to the checkout. <In `docs` mode the same worktree holds the edits; `spec-apply apply` writes them into the documents.>

| # | From | Document / section | What changes | Relation | Basis | Auto-approvable | Status |
| --- | --- | --- | --- | --- | --- | --- | --- |
| SD1 | V1 | <doc § section> | <the sentence in the document's own words; `(unconfirmed)` when inferred> | adds / strengthens / stale / amends / contradicts | stated / inferred | yes / no | 🟡 Open |

<An `Undesirable` change has its alternative written here, as its own row.> **Next:** `spec-apply approve <workdir> <ids>` while rows are open · `spec-apply build <workdir>` once decided · `spec-apply apply <workdir> --to checkout` once built.

## Specification decisions

Each row is gated by A1–A5 (decision-gate.md §9): it only adds; it contradicts no rule, decision or other row; it changes no security rule, architecture or interface; it is low risk with no open side effect; a source states it. The verdict says `auto-approvable` or `needs-human (An)`; approval is by a person, or by `--auto-approve-specs` for what it may.

| # | Addition | A1 | A2 | A3 | A4 | A5 | Verdict | Status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| [SD1](#sd1-<slug>) | <one line> | yes | yes | yes | yes | yes — <source> | auto-approvable | 🟢 Approved (auto), <YYYY-MM-DD>, --auto-approve-specs |
| [SD2](#sd2-<slug>) | <one line> | yes | yes | yes | yes | **no** — inferred | needs-human (A5) | 🟡 Open |
| [SD3](#sd3-<slug>) | <one line> | yes | **no** — R2 design | — | — | yes — description | needs-human (A2) | 🟢 Approved, <YYYY-MM-DD>, <who> |

### SD1. <The addition in one sentence>

<Where it lands (document, section); the rule it sits beside; the rows it rests on; for a `needs-human` verdict, the rule or row that makes it a choice; the commit in `spec-wt`.>

## Specification gate

**Result:** <pass | pass-with-proposals | limited | redesign-part | redesign | stop>. <The reasons.> Unread sources: <P-ids, or none>.

<The *Solution scores*, *Part scores* and *Part verdicts* tables of `01-spec-gate.md`; the partial scores and their evidence are in `01-spec-alternatives.md`.>

**Questions for the author.** <One per stopping row: the two quotes, what each would mean for the code, the answer that settles it — approving the Open contradiction row is one form of it. After `redesign`: switch to the better design, or keep this one. After `redesign-part`: one question per replaced part, switch that part or keep it. Or "None".>

## Used by

| Review | Path | Skill |
| --- | --- | --- |
| <topic>-review.md | `<path>` | design-code-review-v2 |

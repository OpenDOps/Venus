# Shared report step: assemble the review file, then close

Used by every review skill after its decisions are gated — [design-code-review-v2](../design-code-review-v2/SKILL.md) as Step 6, [security-audit-review](../security-audit-review/SKILL.md) as its report phase — so that every review in a repository reads the same way and `resolve`, `spec-sync`, and `implement-fixes` can consume any of them without caring which skill wrote it.

## 1. Assemble from the artifacts, not from memory

Write the review next to the reviewed document (or at `--out`), from [templates/review-template.md](templates/review-template.md), reading only the work directory's files ([rule-register.md](rule-register.md) §0). The review can be regenerated from the artifacts at any time.

1. **Header:** target and scope, date, method (which passes and scanners ran, which did not, hunter/verifier/agent counts), the rechecked-clean list, the Live/Latent legend, the progress line (open issues by severity; decisions by status; experiment outcomes), and the authority levels the register found. A security review adds its attack-surface diagram here.
2. **Context:** the Domain Context Profile (design review) or the attack-surface map (security review), from `02-context.md`.
3. **Decisions block** (from `05-decisions.md`): the summary table with a **Verdict** column (`auto-takeable` / `needs-human (Cn)`), the fix order, then each decision with context, diagram, options (each with its **What each option touches** line), impact, and its **Auto-take verdict** line for the recommended option — the why, the rule and experiment ids, the amendments. The two matrices stay in `05-decisions.md` (inlined under a "Decision gate" subsection only when there are few decisions).
4. **Issues block** (from `04-verification.md`): the severity-ordered table (`C`, `H`, `M`, `L`), then one section per issue with **Where** (rule ids included), **Affects**, **Flow**, **Fix** + **Test**, **Trade-offs**, and the **Decision** pointer. Merge without loss: a merged child keeps its own line in the parent's flow and its own test.
5. **Skill extensions** go here, between the issues and the coverage material — a security review adds *Needs validation* (no severity), *Rejected* (one line each), and the coverage-ledger table; a design review adds its cross-role failure chains.
6. **Verification material:** the experiments table (from `04-experiments.md`), the rule register and coverage summary (rules by level, rules with no locus, rows checked / with findings / `n/a`; remaining blanks listed honestly), the `--known` table when one was given, the coverage map (from `02-context.md`), and **Doc updates** — grouped as *landed* and *still to land* once spec sync has run.
7. Verify every internal and cross-file markdown anchor matches its heading slug; stable anchors are `## C1. <Title>`, `### D1. <Title>`; every issue has a back-to-summary link. Run `scripts/status-colors.py <review-file> --check`: every status of the two tables and of each issue carries its color marker (`scripts/status-colors.py <review-file>` sets the ones a writer left out).
8. Mark the step `complete` in `00-run.md`.

## 2. Close

Report: counts by severity; experiment outcomes (confirmed / disproved / blocked); the rule register (levels found, rules, rules without a code locus); coverage totals and any unfilled rows; `--known` outcomes; the fix order; **decisions by verdict** (`auto-takeable` with the one-line why each; `needs-human` as the open questions, each with the rule or decision that blocks it); the spec sync when it ran (or how to run it: `sync <review-file>`, `review --autofix-specs`); any escalation to another skill; and the work directory path. Then stop: fixes wait for decisions — the auto-takeable ones for the user's go-ahead, the others for a choice — and run through `implement-fixes`.

## 3. Shared conventions

- Statuses carry their color marker, in the two summary tables, in each issue's `**Status:**` line and on the dated markers of the Fix order: 🟢 finished — an issue `Done` or `Accepted`, a decision `Taken` (any form) or `Closed`; 🟡 in hand or waiting on a choice — an issue `In progress`, `Testing` or `Blocked`, a decision `Open` or `Taken in part`; 🔴 to do — an issue `Open`. A status is the word after the marker. The path of an issue: `🔴 Open` → `🟡 In progress` → `🟡 Testing` → `🟢 Done` (with an `**Actual:**` paragraph naming functions and tests); after a failed fix back to `🔴 Open` with a one-line note, or `🟡 Blocked` while something outside the run is missing. The review skills write `Open`; `implement-fixes` writes the rest in the review file as its run goes on ([its reference](../implement-fixes/reference.md), §11). Decisions `Open` → `Taken` (with the option, the date, and the verdict they were taken under).
- Code by file and function name; line numbers move. Every rule, locus, decision, and experiment is cited by id.
- A machine-readable twin (`findings.json`) may sit next to a security review; it must agree with the issues block.
- Report faithfully: what ran, what was skipped, what stays uncovered.

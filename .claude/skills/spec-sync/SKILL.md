---
name: spec-sync
description: Aligns a project's design documents, subplans, step-by-step plans, and READMEs to the decisions that were taken in a review file written by design-code-review-v2 or security-audit-review (auto-takeable or taken by hand). Reads the review's Decisions block and rule register, plans one edit per touched rule (add sentences, table rows, Do-not lines, interface additions, dated amendments; for human-taken decisions also level-1 rewrites), applies them across every document level with the decision id and date, updates the register and the review's Doc updates lines, and writes a 06-spec-sync.md report. The same module every review skill (design-code-review-v2, security-audit-review) runs as its optional Step 7 with --autofix-specs. Use when asked to update, align, or fix the design or spec docs after decisions were taken, or to land taken decisions into the docs.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, write, and edit tools.
metadata:
  version: "1.0"
---

# Spec sync — align the documents to the taken decisions

Runs one module: [../review-core/spec-sync.md](../review-core/spec-sync.md). Read it first; this file only says when and how to start it.

`$ARGUMENTS` is `<review-file>` `[--only D3,D5]` `[--dry-run]` `[--yes]` `[--workdir <dir>]`.

## When to run

- After decisions in a review were **taken by hand** — `resolve --decision D3=2 …` of either review skill, or a status edit in the review file — and the design, subplans, plan, and READMEs still describe the old behaviour.
- After an earlier `review` ran **without** `--autofix-specs` and the auto-takeable decisions should land in the documents after all.
- Not after `review`/`audit --autofix-specs` or `resolve`: both already ran the module.

## What it does

1. Reads the review's Decisions block (statuses, verdict lines, "what each option touches" lines) and `05-decisions.md` when the work directory exists.
2. Loads the rule register `01-rules.md` from `.review-work/<review-stem>/`, or bootstraps one from the decisions' cited rules before any edit.
3. For every decision with status `Taken`, with its recorded option, plans the edits per relation: `restores` → no design change (plan "shipped" lines get a dated note); `strengthens` / `adds` → sentences, rows, Do-not lines, interface additions across every level that restates the rule; `amends` → a dated rewrite at the level the option amends — level 1 only for a decision a person took, shown for confirmation unless `--yes`.
4. Applies the edits with the decision id and date, updates the register (amended rules keep their id, added rules get the next id), marks the review's Doc updates lines as landed, verifies anchors and stale restatements, and writes `06-spec-sync.md`.

## Rules

- Only `Taken` decisions, only their recorded option; open decisions are never applied; a `Taken` decision without a recorded option is asked for.
- Documents only: never code, never the review's issues, never a rule the decision does not touch, never a plan gate or exit (unless a person's chosen option explicitly amends it).
- `--dry-run` writes the edit list and a `status: planned` artifact and changes no document.
- Report: decisions applied, files and sections edited, register rows added or amended, what was refused and why, and the artifact path.

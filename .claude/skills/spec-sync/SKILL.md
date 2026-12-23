---
name: spec-sync
description: Proposes the document edits that follow from the decisions taken in a review file written by design-code-review-v2 or security-audit-review (auto-takeable or taken by hand). Reads the review's Decisions block and rule register, plans one edit per touched rule (add sentences, table rows, Do-not lines, interface additions, dated amendments; for human-taken decisions also level-1 rewrites), writes each edit in the document's own words into the spec worktree as one commit and one row of the spec-change ledger (SD, status Open), updates the register and the review's Doc updates lines (proposed, not landed), and writes a 06-spec-sync.md report. The checkout is never edited; spec-apply approves, builds and applies the rows. The same module every review skill (design-code-review-v2, security-audit-review) runs as Step 7 after every autotake, and that a rereview beside implement-fixes runs for the decisions it takes. Use when asked to update, align, or fix the design or spec docs after decisions were taken.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, write, and edit tools, and git.
metadata:
  version: "2.0"
---

# Spec sync — propose the documents for the taken decisions

Runs one module: [../review-core/spec-sync.md](../review-core/spec-sync.md). Read it first; this file only says when and how to start it.

`$ARGUMENTS` is `<review-file>` `[--only D3,D5]` `[--dry-run]` `[--yes]` `[--workdir <dir>]`.

## When to run

- After decisions in a review were **taken by hand** — `resolve --decision D3=2 …` of either review skill, or a status edit in the review file — and the design, subplans, plan, and READMEs still describe the old behaviour.
- After an earlier `review`, `audit`, or rereview left a `Taken` decision whose Doc updates lines are still to propose.
- Not after a current `review`, `audit`, `resolve`, or rereview autotake: those already ran the module for the decisions they took.

## What it does

1. Reads the review's Decisions block (statuses, verdict lines, "what each option touches" lines) and `05-decisions.md` when the work directory exists.
2. Loads the rule register `01-rules.md` from `.review-work/<review-stem>/`, or bootstraps one from the decisions' cited rules before any edit. Cuts the spec worktree `<workdir>/spec-wt/` with [../review-core/scripts/spec-worktree.py](../review-core/scripts/spec-worktree.py) `create` when it does not exist.
3. For every decision with status `Taken`, with its recorded option, plans the edits per relation: `restores` → no design change (plan "shipped" lines get a dated note); `strengthens` / `adds` → sentences, rows, Do-not lines, interface additions across every level that restates the rule; `amends` → a dated rewrite at the level the option amends — level 1 only for a decision a person took, shown for confirmation unless `--yes`.
4. Writes each edit in the document's own words into the worktree, without review decision ids in the document or the commit message, and records it with `spec-worktree.py add` as one `SD` row of `06-spec-changes.md`, status `Open`; updates the register (amended rules keep their id, added rules get the next id); marks the review's Doc updates lines as **proposed**; verifies anchors and stale restatements in the worktree; and writes `06-spec-sync.md` with the next command, `spec-apply approve <workdir> <ids>`.

## Rules

- The checkout is never edited, in any mode: every edit goes to `<workdir>/spec-wt/` and one row of `06-spec-changes.md`; only [spec-apply](../spec-apply/SKILL.md) `apply` lands it.
- Only `Taken` decisions, only their recorded option; open decisions are never applied; a `Taken` decision without a recorded option is asked for.
- Documents only: never code, never the review's issues, never a rule the decision does not touch, never a plan gate or exit (unless a person's chosen option explicitly amends it). An issue whose status is `Overstated` or `Accepted` produces no document edit.
- `--dry-run` writes the edit list and a `status: planned` artifact and changes no document.
- Report: decisions applied, files and sections edited, the `SD` rows written (Open), register rows added or amended, what was refused and why, the artifact path, and the next `spec-apply` command.

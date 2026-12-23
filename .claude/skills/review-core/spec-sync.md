# Spec sync: align design, subplans, plan, and READMEs to taken decisions

One module, two entry points:

- **Automatic** — Step 7 of a review skill ([design-code-review-v2](../design-code-review-v2/SKILL.md), [security-audit-review](../security-audit-review/SKILL.md)), and of every autotake: `review`, `audit`, `resolve` for the auto-takeable decisions it takes, `recheck` when a re-gated decision is taken, and a rereview beside `implement-fixes`. It runs as soon as those decisions are marked `Taken (auto)`. `--autofix-specs` is not required. It applies the **auto-takeable** decisions with their recommended option. Those decisions passed the gate, so they contradict no plan: the run is **additions, not rule changes** — new sentences, rows, Do-not lines, interface additions, and the lower-level amendments the verdicts listed. Every edit becomes a row of the spec-change ledger (`SD`, status `Open`): it is a rule only once approved, and it is applied only by [spec-apply](../spec-apply/SKILL.md).
- **Manual** — the standalone `spec-sync` skill ([`../spec-sync/SKILL.md`](../spec-sync/SKILL.md)), or the `sync` mode of a review skill, after decisions were **taken by hand** (`--decision`, or a status edit in the review file). It applies every decision whose status is `Taken`, with the option that was chosen — including level-1 amendments, because a person decided them; taking a `D` by hand also approves the ledger rows its option notes list ([decision-gate.md](decision-gate.md) §8).

Both entry points run the procedure below and write the same artifact. Code is never touched; the review's issues are never touched; **the checkout is never touched** — every edit goes to `<workdir>/spec-wt/` and lands only through `spec-apply apply`. An issue whose status is `Overstated` produces no document edit, the same as `Accepted`.

## 1. Inputs

1. **The review file.** Its Decisions block: per decision the status (`Open`; `Taken (auto)`; or `Taken: <option>`), each written with its color marker in front (`🟡 Open`, `🟢 Taken…`, `🟡 Taken in part`) — a reader matches the word after the marker, the **Auto-take verdict** line, and the **What each option touches** line. When the work directory exists, `05-decisions.md` supplies the option notes and matrices in full.
2. **The rule register** `01-rules.md` from `.review-work/<review-stem>/`. When it is missing (the review predates the register, or was written elsewhere), **bootstrap it first** (§3, step 2): no document is edited before every touched rule has an id and a level.
3. **The documents by authority level** — design (1), subplan (2), plan (3), README (4) — from the register's `source` column. The documents read in Steps 1–3 of the review; the register is their index.
4. **The spec worktree and the ledger.** `<workdir>/spec-wt/` ([scripts/spec-worktree.py](scripts/spec-worktree.py) `create` cuts it when absent) and the ledger `06-spec-changes.md`. Every edit this module makes is committed there as one `SD` row (§2). The rows the specification audit already wrote (`SD1…`, [spec-audit.md](spec-audit.md) §9) are the other source: they are in the worktree already and are never written twice; this module only approves the ones a person's `D` decision covers.

## 2. Scope and safety rules

- **Apply only decisions with status `Taken`, each with its recorded option.** An open decision is never applied. A `Taken` decision without a recorded option is asked for, never guessed.
- **Write to the spec worktree, never to the checkout.** In every mode — `pr`, `diff`, `docs`, and the plain review of a document — the documents edited are those of `<workdir>/spec-wt/`; the checkout's documents stay as they are. Each edit is **one commit and one ledger row**: `spec-worktree.py <workdir> add --id SD<n> --from D<n> --file <path>… --section <section> --relation <adds|strengthens|stale|amends|contradicts> --basis stated [--depends SD<m>]` after the file is edited in the worktree; the commit message names the change, never an id. The row starts `Open`; a person approves it with [spec-apply](../spec-apply/SKILL.md), or `--auto-approve-specs` approves what it may (A1–A5, [decision-gate.md](decision-gate.md) §9); `spec-apply build` makes `01-spec-approved.patch` and `apply` lands it. Where this module says *landed*, read **proposed** until `spec-apply apply` marks the line landed. A change written over another one in the same section declares `--depends`.
- **Automatic path: additions only.** Allowed relations are `restores` (no design text change), `strengthens`, `adds`, additive interface changes, and an `amends` at levels 2–4 **that the verdict listed**. A level-1 `amends` on this path means the verdict was wrong: stop, report it, change nothing.
- **Manual path: the chosen option's relations, all of them**, including a level-1 `amends`. Show every planned level-1 rewrite to the user before applying it unless the user has already said to go ahead.
- **Never edit:** code; the review's issues; a plan `gate` or `exit` rule — unless the chosen option explicitly amends that gate, which only the manual path may do, and then the gate row gets a dated note and the artifact says so. An issue whose status is `Overstated` or `Accepted` produces no document edit.
- **Never edit a rule the decision does not touch.** The option notes are the whole edit list; a rule not in them stays as it is, even when the text nearby looks wrong (that is a finding for the next review, not a sync edit).
- **Every edit states the new behaviour in the document's own words.** Review decision ids (`D4`, `R-D2`) stay in the review file, the register, and `06-spec-sync.md`. They are not written into the document. A dated note is allowed when the document already keeps history; the note still omits the decision id.
- **Never delete a rule silently.** The previous wording is recorded in the artifact (`before`); the document states the new rule, with a dated note when the document's style keeps history (step plans) and without one when it is a living design that states the current rule.
- **Edit the design first, then every document that restates the rule** (subplan, plan, README), found by searching each document for the rule's key terms. A stale restatement is a defect of the sync: re-run the search at the end.

## 3. Procedure

1. **Load.** Decisions with statuses and option notes; the register; the documents. Record the run in `00-run.md` (step 7 `in_progress`).
2. **Bootstrap the register when missing.** From each `Taken` decision's cited rules and document sections, write `01-rules.md` into `.review-work/<review-stem>/` (create the directory): one row per cited statement, level by the authority table in [rule-register.md](rule-register.md), `source` anchors, `kind`, numbered from `R1`. Mark the header `bootstrapped: YYYY-MM-DD`. Later runs reuse and extend it.
3. **Plan the edits.** For each `Taken` decision and each rule its option touches, one entry in the edit list — file, section (from the register's anchor), action, exact text:

   | Relation | Design (level 1) | Lower levels that restate it | Register |
   | --- | --- | --- | --- |
   | `restores` | unchanged | a plan *Done/Shipped* line that claims the behaviour gets a dated note that the code does not do it yet (issue ids) | unchanged |
   | `strengthens` | one sentence next to the rule, stating the stricter condition; a Do-not line when it is a prohibition | the restatements get the same sentence | same id, note `strengthened by Dn` |
   | `adds` | one sentence where sibling rules live; a table row when rules of that kind live in a table; a Do-not line when it is a prohibition | the plan step gets a dated bullet that states the new behaviour; the README gets its operator line | **new row**, next id, level 1 |
   | `amends` (levels 2–4, automatic path) | unchanged | the line is rewritten; a dated amendment note may stay when the document keeps history, without the decision id | same id, note `amended by Dn (level n)`, `before` recorded |
   | `amends` (level 1, manual path only) | the rule's sentence is rewritten to the new rule | every restatement in lower levels is rewritten the same way | same id, note `amended by Dn (level 1)`, `before` recorded |
   | interface (additive) | the interface definition gains the parameter, field, or value | every document that lists the interface | same id (interface rule), note |

4. **Apply in the worktree** with the smallest diff that keeps the document's voice and structure, then `spec-worktree.py add` the decision's files as one `SD` row (`--from D<n>`, `--relation` from the table above, `--depends` when it was written over another change). One decision at a time; after each decision, its edits are complete across all levels before the next begins.
5. **Update the register:** amended rules keep their id and gain the note; added rules get the next ids; `source` anchors stay current when a heading changed.
6. **Mark the review's Doc updates lines** for the applied decisions as **proposed** (`proposed YYYY-MM-DD, Dn → SD<m>, Open`), so the review, the ledger and the documents agree; `spec-apply apply` is what later marks a line landed. A status this module writes carries its marker (`🟢 Taken (auto), option A, …`; `🟡 Taken in part`); `../scripts/status-colors.py <review-file>` sets or corrects every marker of the file, and `--check` verifies them.
7. **Verify.** Every internal and cross-file anchor in each edited document resolves. Every `Taken` decision has at least one edit, or an explicit `no document change (restores R…)` entry. Re-run the key-term search for each amended rule: no stale restatement remains. The register has a row for every rule the edits mention.
8. **Write `06-spec-sync.md`** (header: `step: 7`, `role: parent`, `status`, `date`, `inputs`) and mark step 7 in `00-run.md`:

   ```
   ## Proposed
   | decision | status / option | relation | file | section | before → after (gist) | SD | register |
   | D2 | Taken (auto) / o1 | adds | design.md | #limits | — → "a peer-supplied position never raises the bound past …" | SD4 | R31 added |
   | D3 | Taken (auto) / o1 | amends (level 2) | subplan.md | #compaction | "nothing is compacted before the archive" → "the cold table is compacted by its floor …" | SD5 | R44 amended |

   ## No document change
   | decision | reason |
   | D1 | restores R3, R7; the design already states it; plan step 4 "Shipped" line noted |

   ## Refused
   | decision | why |        (automatic path only: a level-1 amend, a gate edit, an open decision)

   ## Verification
   anchors checked per file in spec-wt; restatement searches re-run; register rows added / amended; ledger rows Open, next: spec-apply approve <workdir> SD4,SD5
   ```

## 4. What "addition, not rule change" looks like

- A sentence added next to the rule it strengthens: "…; a peer-supplied value never moves the bound past that ceiling."
- A new row in an existing table (a restore table, a policy table), a new Do-not line, a new value in an enumerated list of reasons.
- A dated bullet under a plan step that states the new behaviour; the step's *Done/Shipped* text stays as the record of what shipped.
- A dated amendment inside a lower-level sentence, only when the verdict listed it.
- The interface definition gains an optional parameter and every list of it is updated.

Never on the automatic path: a rewritten design sentence, a changed default, a removed row, a changed gate.

## 5. Standalone use

`spec-sync <review-file>` (or `design-code-review-v2 sync <review-file>`, `security-audit-review sync <review-file>`) `[--only D3,D5]` `[--dry-run]` `[--yes]`:

- Read the Decisions block; for each `Taken` decision take the recorded option — from the status text (`Taken: option 2`), from a `--decision` record in the run log, or from the review's decision paragraph (`**Taken (date).** …`).
- `--dry-run` writes the edit list and the artifact with `status: planned` and touches no document.
- Without `--yes`, show the planned level-1 rewrites and gate edits and wait for the go-ahead; additions and lower-level amendments listed by a verdict need no confirmation.
- Then run §3 steps 3–8 unchanged.

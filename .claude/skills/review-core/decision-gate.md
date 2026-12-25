# Decision gate: which decisions can be taken automatically

Used by every review skill ([README.md](README.md)) — Step 1 builds the **rule register** ([rule-register.md](rule-register.md)), Step 5 runs the **gate**. The question the gate answers: is a decision a *technical decision that fits the design* (take it with the recommended option, no human needed), or a *design choice* (a person decides)?

A decision is **auto-takeable** when taking its recommended option changes no written rule, conflicts with no other decision (taken or still open), and leaves the architecture alone. Everything else is **needs-human**. The verdict is never asserted: it is derived from two matrices that name the rules and the decisions it rests on, and those matrices are persisted with the decisions.

## 1. Authority levels

Documents do not weigh the same. A lower level may refine a higher one, never contradict it; when a lower-level line already contradicts a higher-level rule, the higher one wins and the lower line is wrong.

| Level | Name | What belongs here |
| --- | --- | --- |
| 1 | **design** | The design of record and the documents it links as design: architecture, layers and ownership, data model, invariants, interfaces, durability and availability model |
| 2 | **subplan** | Step specifications that refine the design (a recovery spec, a migration spec, a protocol note) |
| 3 | **plan** | The step-by-step implementation plan and its board/state file: work items, Do-not lists, gates, exit criteria |
| 4 | **readme** | Operator and user documentation: how to run, how to operate, defaults as explained to people |

Collect every level the project has. A project may have a design and no plan, or a plan and no subplan: record which levels were found ("levels present: design, plan"), never skip the register because a level is missing. The minimum is the design document; if even that is absent, the target document itself is level 1 and the gate says so in its header.

## 2. Rule register (Step 1 → `01-rules.md`)

Built by the shared input step, [rule-register.md](rule-register.md) §1: one row per normative statement with a stable id (`R1`, `R2`, …), an authority level, its source anchor, its kind, and its code locus. The gate reads three things from it: the **level** (C1, C4), the **kind** (`interface` for C2, `ownership` for C5, `gate`/`exit` for C4), and the **anchor** each option note cites.

## 3. Relations

**Option `o` of a decision versus rule `r`:**

| Relation | Meaning | Design text |
| --- | --- | --- |
| `restores` | The code deviates from `r`; `o` makes the code match `r`. | unchanged |
| `strengthens` | `o` forbids a superset of what `r` forbids and allows nothing `r` forbids. | unchanged, still true |
| `adds` | No rule addresses the point; `o` introduces a rule that contradicts nothing. | gains a sentence |
| `amends` | `o` requires changing `r`'s wording: a table row, a default, an interface, a rule. | rewritten |
| `contradicts` | `o` violates `r` while `r` stays. | — (never acceptable; drop the option) |
| `—` | `o` does not touch `r`'s area. | unchanged |

**Option `oᵢ` of decision `D` versus option `oⱼ` of decision `D′`:**

| Relation | Meaning |
| --- | --- |
| `compatible` | Both can be implemented and both keep every rule they touch. |
| `conflicts` | They cannot both hold (one must be given up). |
| `pre-empts` | Taking `oᵢ` makes `oⱼ` impossible, so `D′` is decided implicitly by `D`. |
| `independent` | No shared rule and no shared locus. |

## 4. Criteria — auto-takeable iff C1–C7 all hold

Let `o₁` be the recommended option of decision `D`; `Rules` the register; `Plan` the level-3 rules; `Dec` every other decision, taken or open, with **all** of their options.

**C1 — No rule change in the design of record.** For every `r ∈ Rules` that `D` touches, `o₁` `restores`, `strengthens`, or `adds`. An `amends` at level 1 fails C1: that is a design change. An `amends` at levels 2–4 passes only when the amended row already contradicts a level-1 rule, which the verdict cites; the amended line is recorded in the verdict's `amendments`. A `contradicts` on any option removes that option from the decision before the gate runs.

**C2 — Interface stability.** `o₁` changes no level-1 `interface` rule except additively: a new optional parameter, a new field, a new enum or status value. The documented semantics of the interface stay the same.

**C3 — Consistency with decisions.** For every `T ∈ Dec` taken and every `O ∈ Dec` open, and for **each option** of `O`: `o₁` is `compatible` with it. Any `conflicts` fails C3. A `pre-empts` of an open decision's option fails C3 as well: an open decision must not be decided by side effect. (Taking the decision it would pre-empt first, or downgrading to the non-pre-empting option, is the way out — both are human choices.) The option under test is `o₁` only: the verdict of `D` never depends on `D`'s own alternatives (C6 is the one exception). What must be exhaustive is the other side — a taken decision contributes its taken option, an open one contributes every option — because pre-empting an alternative nobody has chosen yet is still deciding that decision.

**C4 — Consistency with the plan.** `o₁` `contradicts` no level-3 `rule`, `do-not`, `gate`, or `exit`. A contradiction with a step's *Done/Shipped* description (what the code did, not a rule) is allowed and becomes a dated amendment. A `gate` or `exit` is never amended by the gate; that fails C4.

**C5 — Containment.** The change stays inside the components the level-1 `ownership` rules already assign to it. No new process, external dependency, store, or operator concept — a new status value or a log line is fine, a new knob an operator must understand is not.

**C6 — Not an architectural choice.** Under `o₁` the layers, ownership split, data model, durability/availability model, and deployment shape are unchanged. If **any** option of `D` would change one of them, `D` is architectural and `needs-human` regardless of the recommendation. This is the only criterion that looks at `D`'s alternatives: an architectural alternative means the question itself is a design question, and auto-taking `o₁` would settle it by side effect. A version-isolation option (§4a) adds a store, table, key, or namespace: it is architectural, and omitting it so that a local repair can be auto-taken fails C6. A reuse fix — merging two implementations of a rule into one — moves the rule's body into one package and adds import edges from the other sites to it: when the design already names that package as the rule's home, the layers are unchanged and the option passes; when the edge is new between packages the design keeps apart (a host binary that must not link a shared tree), the layering changes and the option is `needs-human (C6)`; an edge a level-1 `ownership` rule forbids is a `contradicts`, which drops the option before the gate.

**C7 — Evidence.** `o₁`'s correctness is established — a confirmed `unit` or `framework` experiment (`04-experiments.md`; a `reader` experiment is not evidence, [oracle.md](oracle.md) §2b) or a rule it `restores` — and the alternative's cost is written down. No auto-take on a hypothesis. An `o₁` whose Fix cost does not show that it can be built where it runs (every lock it takes checked against the locks held there, by the code and by the framework that calls it, and every call it adds reachable from there) fails C7. A decision whose stored value is **Build-only** ([oracle.md](oracle.md) §2a) fails C7 until a person has checked whether that build's data is kept.

Evaluate in order and stop at the first failure; the verdict records which criterion failed and the rows that show it.

## 4a. Version isolation first

This rule decides the options of a decision whose finding depends on a stored record. It is applied when the decisions are written (Step 5a), before the gate. It applies only when the stored value is **Shown** ([oracle.md](oracle.md) §2a). For a **Build-only** value the first option is the manual check, and a versioned store is not offered until that check finds kept data.

It applies when builds with different formats of a record can share its store, and nothing in the table, key, or namespace separates that record by format. The storage version follows the record format, not the release name: it changes only when the format of that record changes.

If a finding comes from another build's rows, whether those rows were stored before the change or written later, the first option is a separate store for the new format. For an SQL table, write it as **a new table, used by this version and every later version until the format changes again**, and name the table. Use a key or a namespace only where the old writer cannot write to it. A version column in the same row is not separation when the old writer replaces the whole row. That option closes every writer of the old format, including a later overwrite of a row the new build already stored.

Recommend it when the new build can rebuild the record, or does not need the old rows. Otherwise offer it, and write its migration cost. In both cases write who removes old rows from the new store, and when the old table can be dropped. List the local repairs after it — read the source of truth, refuse, or keep a prior value — and say which writers each local repair leaves open.

Do not offer it for a race between builds with the same format, or for a record already separated by version. It adds a store, so C5 and C6 fail and the decision stays `needs-human`. Do not drop it so that a local repair can be auto-taken.

## 5. Procedure (Step 5b) and the `05-decisions.md` artifact

Run after the decisions themselves are written (Step 5a), in the same artifact. Three parts: **option notes** (one row per option — what it touches and what it contradicts, if anything), the two **matrices** (relations only, derived from the notes), and the **verdicts** (computed from the recommended option's row of its own decision and every row of the other decisions).

```
step:    5
role:    parent
status:  complete
date:    <YYYY-MM-DD HH:MM>
inputs:  01-rules.md, 04-verification.md, 04-experiments.md, <earlier reviews' decisions>

## Decisions
D1 … Dn   (one-sentence choice, context, diagram, options, trade-offs, impact, invariant notes — as before)

## Option notes
One row per option of every decision. Nothing is offered without its cost: name what each option touches, amends, contradicts, or pre-empts — and, for a reuse decision (two implementations of one rule), the import edge each option adds or moves between packages, which C5 and C6 read against the `ownership` rules.
| decision | option | restores | strengthens | adds | amends (level) | contradicts | conflicts / pre-empts | note |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| D1 | o1 | R3, R7 | R4 | — | — | — | — | handler exits on lease loss and re-acquires on a backoff, as R3 and the exit criterion say |
| D1 | o2 | R3 | — | — | R7 (plan) | — | — | leaves the workspace unwritable until restart; rewrites the exit criterion |
| D2 | o1 | — | — | R9 (additive) | — | — | — | one optional parameter on the hook; semantics unchanged |
| D2 | o2 | — | — | — | — | R2 | pre-empts D3 o1 (R12) | dropped: contradicts the interface rule |

## Decision × rule matrix
| rule | level | D1 o1 | D1 o2 | D2 o1 | D2 o2 | D3 o1 | D3 o2 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| R3 | design | restores | contradicts | — | — | strengthens | — |
| R9 | design | — | — | amends | — | adds | — |
| R4 | plan | strengthens | — | — | — | — | — |
| R5 | plan | — | — | — | — | — | — |

Only rules touched by at least one option are listed. A `contradicts` cell removes that option
from its decision (write "option dropped: contradicts R3") before the matrices are read.
The verdict of a decision reads the `o1` row of its own decision and every row of the other
decisions. Its alternatives' rows exist for the reader and for overrides: a person sees what each
option would touch or amend, and `--decision Dn=2` is checked against them before it is applied.

## Decision × decision matrix
Only pairs that share a rule or a locus are listed; every unlisted pair is independent.
| pair | options | relation | shared rules | note |
| --- | --- | --- | --- | --- |
| D1 × D3 | o1 × o1 | compatible | R3 | D1 restores R3, D3 strengthens it |
| D2 × D3 | o2 × o1 | pre-empts | R9, R12 | D2 o2 removes the field D3 o1 reads: D3 would be decided by D2 |

## Verdicts
| decision | verdict | failed | why (one line) | evidence | amendments |
| --- | --- | --- | --- | --- | --- |
| D1 | auto-takeable | — | o1 restores R3 and strengthens R4; no interface, ownership, or model change | R3, R4; E2 | — |
| D2 | needs-human | C1 | o1 amends interface R9 at level 1 | R9 | — |
| D3 | needs-human | C3 | o1 pre-empts D2's alternative on R12 | R3, R9, R12 | — |
```

- The verdict is computed on the **recommended option only** (C6 excepted); the matrices still cover **every** option of every decision, so the reader sees what an alternative would do, an option that contradicts a rule is dropped before it is offered, and an override can be checked. For consistency with other decisions, the comparison runs over the taken option of each taken decision and **every** option of each open one.
- Decisions taken in earlier reviews of the same target count as `T ∈ Dec`: list them with their taken option, because a new decision can contradict an old one.
- A `needs-human` verdict is a result, not a failure: it tells the reader exactly which rule or decision makes the choice a design choice.

## 6. What the review file shows

The review's Decisions block carries one verdict per decision — a `Verdict` column in the summary table (`auto-takeable` / `needs-human (Cn)`) and, under each decision, one line:

> **Auto-take verdict:** auto-takeable — o1 restores R3 and strengthens R4; no interface, ownership, or model change. Evidence: R3, R4, E2. Matrices: `.review-work/<review-stem>/05-decisions.md`.

Under each option in the review, one line of **what it touches**: the rules it restores, strengthens, adds, or amends, and what it contradicts or pre-empts, if anything.

The matrices themselves live in the artifact (and in the review only when there are few decisions); the review never states a verdict without the rule ids it rests on.

After the gate, every `auto-takeable` decision is autotaken (§8). Remaining `auto-takeable` decisions in `resolve` are taken with their recommended option by default; `needs-human` decisions are asked for. A person can still override any auto-take with `--decision Dn=k`. Spec sync runs for every decision that take records.

## 7. Worked example (generic)

Design (level 1): "A request whose outcome is unknown after a transport error keeps its slot and is retried with the same body" (R1, rule); "Hooks: `on_discard(set, keys)`" (R2, interface); "Do not give a caller a new slot while an unconfirmed body is outstanding" (R3, do-not); "Capacity is raised by adding workers; a worker joins by copying state from a warm one" (R4, rule). Subplan (level 2): "Until the archive exists, the service does not compact the cold table" (R5). Plan (level 3): "Do not drop a worker's partition before its replacement is warm" (R6); "Exit: two services, one dies, the other serves within one lease" (R7). README (level 4): "Draining a worker moves its partitions to the next homes" (R8).

- **D1: what to do when a service loses its lease mid-request.** o1 exit the handler and re-acquire on a backoff (`restores` R1, `restores` R7); o2 exit the handler only (`restores` R1, `amends` R7 at level 3, which restates the level-1 availability rule — would need that rule cited). Verdict: **auto-takeable** (o1; evidence R1, R7, experiment E1).
- **D2: how `on_discard` names the discarded work.** o1 pass the record ids read from the journal (`adds` to R2: one optional parameter); o2 encode ids into the opaque tag (`strengthens` nothing, `conflicts` with nothing, bloats the tag — documented cost). Verdict: **auto-takeable** (o1; evidence R2, E3).
- **D3: compact the cold table before the archive exists.** o1 compact by its own floor now (`amends` R5 at level 2, which already contradicts the level-1 rule that the cold table is rebuildable from the journal — cite it); o2 keep both until the archive (`—`). Verdict: **auto-takeable with amendment** (o1; amendment: the subplan line R5).
- **D4: copy state into a new worker by snapshot or by replaying the journal.** o1 snapshot above a threshold (`amends` R4 at level 1, which says "copying state" but the restore table says "replay while the first record is retained"). Verdict: **needs-human (C1)** — the design says two things; a person chooses which line changes.

## 8. Autotake

A verdict of `auto-takeable` is not the take. **Autotake** is the act that follows, on every path that takes decisions: `review`, `audit`, `resolve`, `recheck` when a re-gated decision becomes auto-takeable, and a rereview beside `implement-fixes`.

1. Take every decision whose verdict is `auto-takeable`, with its recommended option. Write `Taken (auto)`, the option, the date, and the verdict into the review's Decisions block (and into `05-decisions.md`).
2. Leave every `needs-human` decision `Open`. A person takes those.
3. Run [spec-sync.md](spec-sync.md) for every decision just taken. Autotake is incomplete until that module has written `06-spec-sync.md` and proposed the review's Doc updates lines (landed only by `spec-apply apply`). `--autofix-specs` is not required: taking an auto-takeable decision always proposes its document edits.

**Autotake still takes `D` decisions, so fixes are not blocked.** Their document edits become rows of the spec-change ledger `06-spec-changes.md` — each one an `SD`, status `Open` — through [spec-sync.md](spec-sync.md), in every mode; nothing is written to the checkout ([spec-audit.md](spec-audit.md) §9). **When a person takes a `D` decision** (`resolve`, `--decision`), that also approves the ledger rows its option notes list: `spec-worktree.py approve` them. An option that touches a rule whose basis is `inferred` fails C7: nobody has confirmed that rule.

A rereview of refindings, or of issues a review held for a follow-up review, runs this same gate and this same autotake. Every auto-takeable decision is taken and spec-synced. Every issue that needs no remaining `needs-human` decision is written into the review file that `implement-fixes` is running, with a Fix the run can brief, and placed on a related wave. Needs-human decisions, and the issues that follow them, stay in the rereview file. The fix run does not stop.

## 9. Specification additions — auto-approvable iff A1–A5 hold

A **specification addition** is a rule proposed for the documents and nothing else: no code changes with it, so it never blocks a fix. It is not a `D` decision. It is gated the same way, as a row `SD1`, `SD2`, … of the spec-change ledger `06-spec-changes.md` ([spec-audit.md](spec-audit.md) §9), and shown in the specification report. An option of a `D` decision that adds a rule is still gated by C1–C7, and its addition becomes a ledger row the same way. Most bare additions fail C7, which wants an experiment or a restored rule; A1–A5 replace that evidence with the assessment of the change ([spec-audit.md](spec-audit.md) §6). The verdict decides **`auto-approvable`**, never *taken*: an addition becomes a rule only when it is approved, and it is applied only by [spec-apply](../spec-apply/SKILL.md).

**A1 — Only adds.** No existing rule changes meaning. The addition is a new sentence, row, Do-not line or interface element beside rules that stay as they are; its ledger relation is `adds`, `strengthens` or `stale` (a restatement brought back to the design's wording), never `amends`.

**A2 — Contradicts nothing.** No rule at any level, no taken or open decision, and no other addition in the same batch. Its matrix row is `adds`, never `contradicts`; its option note names every rule it shares terms or data with and says `compatible` or `—` for each.

**A3 — No security, architecture or interface change.** It weakens no rule on authority, validation, fencing or secrets. It moves no layer, ownership split, data model or deployment shape. An interface rule only gains an optional parameter, a field or a value.

**A4 — Low risk, no open side effect.** Its assessment says `low`, and every side effect of the change is `safe` or `rule added` — never `check in code` or `ask author`.

**A5 — Stated.** A source states it in words. An addition known only from the code (`basis` `inferred`) **fails A5**: it is written to the ledger like any other, but it is never approved automatically — a person decides whether the behaviour it describes is a rule, since the code may be the mistake ([spec-audit.md](spec-audit.md) §3). When it is approved, the sentence lands with `(unconfirmed)` after it.

Evaluate in order and stop at the first failure; the verdict records the failed criterion and the row that shows it, like a `D` verdict. An `auto-approvable` row is approved by `spec-worktree.py approve --clean` — which is what `--auto-approve-specs` runs, after the audit and after the review's spec sync — or by a person with `spec-apply approve <ids>`; approval writes `Approved (auto)` or `Approved`, the date and who into the ledger's `decided` cell, and nothing else: the row is not a rule and nothing is applied until `spec-apply build` and `apply`. A `needs-human (An)` row stays `Open`; a person decides, and `implement-fixes` treats an issue that waits on it as waiting on an open decision.

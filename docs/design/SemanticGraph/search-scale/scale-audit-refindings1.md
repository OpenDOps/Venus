# Search cluster audit: findings and refound decisions

This file records what the implement-fixes run of [scale-audit.md](./scale-audit.md) found on the way — behaviour no issue of the audit describes, edges and false premises of taken decisions, test and harness weaknesses, document debts — and the decisions those findings call for. **Cycle 1:** 2026-12-07 → 2026-12-21, base `sg-search-cluster` at `03aac58f`; the run's artifacts under `.review-work/scale-audit/07-fixes/` (not committed; `99-integration.md` there holds the per-unit rows and the *Findings on the base*), the evidence logs under its `logs/`. Written by the run's orchestrator alone, from the agents' artifacts and its own base checks; code is referenced by function name because lines move. The **Decisions block** on top holds every decision the findings call for (`R-Dn`, numbered apart from the audit's `D`), each with its relation to a taken decision and whether it blocks; the findings follow (`RFn`). Nothing here is taken by the run: a blocking decision holds only the units that intersect it (the hold below), the user takes the decision into the audit's Decisions block by hand or through spec-sync, and the run's next cycle starts from it — a resumed run appends to this file, the next cycle takes the next index ([implement-fixes, reference §13](../../../../.claude/skills/implement-fixes/reference.md#13-findings-and-refound-decisions)).

## Decisions

Decisions the findings call for. `Blocking: yes` holds the run for the units that intersect the decision only; `Blocking: no` is recorded and the units go on. R-D1 was taken as option 3 on 2026-12-21, R-D2 as option 1, and R-D3 as option 1. The tasks are issues of [scale-audit.md](./scale-audit.md): R-D1 is D17 and RF1 is H20, R-D2 is D18 and RF9 is M33, R-D3 is D19 and RF14 is L27. The other findings are H and M and L issues there, mapped in that file's merged index.

<a id="r-d1"></a>

### R-D1. What a claim does when the only data-holding copy's state read is missed while empty `joining` copies answer

**Status:** 🟢 Taken: option 3 (2026-12-21). **Relation:** Amends D14 and D15 — their interaction through an empty fill at a missed read; D13's joining fill is the third party. **Blocking:** yes. In the audit this decision is [D17](./scale-audit.md#d17-what-a-claim-does-when-the-only-data-holding-copys-state-read-is-missed-while-empty-joining-copies-answer). **Evidence:** [RF1](#rf1); `H18-regression-8.log`, `L20-probe-2.log`; H18's regression test for the window, kept in `git show e9a2ee4c:crates/venus-graph/tests/graph_copies.rs`.

**Options.**

1. **An empty copy is not a member until a fill gave it rows** (recommended). A catch-up job that returns at `applied 0 >= job.to 0` leaves the copy `joining`; `promote_ack` counts only copies `in_sync` above lsn 0 that hold a `_repl:state` row, and `admit_unseen`'s "another target" likewise. *Trade-off:* a genuinely fresh set has nothing to promote — its copies stay `joining` until its first write — which costs nothing, because the all-empty claim's `restarted` stays valid for a set with no history; the change is local to `LaneCopy::catch_up`'s early return and the two counters.
2. **A claim does not conclude `restarted` while a live member's read timed out.** The missed read (over `PROBE_DIAL`) is told from an answered-empty one — H9R's `quorum_reached` already separates them — so the read set is not "all empty" and the claim waits the quorum (D11) for the data-holding node instead of electing head 0. *Trade-off:* a claim on a set whose data-holding node is really down waits the quorum instead of restarting — the case D8 exists for; and the fix sits in `fence_read_set`, the function L13's back-off bullet edits.
3. **Both:** 1 makes the damage impossible, 2 makes the wrong election rarer under load.

**Affects** (units not Done, read in the code on 2026-12-21):

- **L13** — by one bullet only: its `fence_read_set` back-off (the quorum wait's 20 ms pass) edits the function option 2 edits. **Paused** until R-D1 is taken — or briefed as L13's other nine bullets (the Postgres pools, `layout_sets`' prefix, the `repl_copy(node_id)` index, `migrate`'s constraint, the pump's `Notify`, `tls_config`, `Layout::read`/`open`, `search_sql`, `pool_health`) if the user prefers to split it.
- The fix of RF1 itself — a new unit under whichever option, with H18's kept test and L20's scenario (a write started `down` or more after the claim) — waits for the decision.

**Does not affect** (checked, unrelated): **M12** (the shard queue: `apply_in_order`, `drain_queue`, `Pending`, `trimmed_behind`, `refill_trimmed` — none in RF1's Where) — resumes; **H11** (retention: `retain`, `aged_through`, the spawned retention, `verify_rows`' per-table count, the maintenance budget, `ensure_one`) — resumes; **L11** (the row check's digest compare on its own task — adjacent, since a stronger row check is what would notice RF1's damage, but its Fix relies on nothing RF1 shows wrong) — scheduled after H11; **L20F**, the documentation units **L17, L21, L22** and the parked **M15, L15** — unaffected.

**Merged under D14, D15 or C2 — to re-read against the decision; the user's call, never reverted by the run:** C2 `6c8e83f1`, H9 `9631c04b`, H9R `b489b8a3` (`fence_read_set`), H18 `93001702` (`promote_ack`), M20 `d9fb9476`, L6 `051ccccb`, M25 `627a5567` (`quorum_reached` in the rederive), L20 `03aac58f` (its C2 pin asserts the write-while-silent case; RF1's is the later write).

<a id="r-d2"></a>

### R-D2. Should a node answer "database does not exist", or should the router's read script check the database itself?

**Status:** 🟢 Taken: option 1 (2026-12-21). **Relation:** New (follows M14). **Blocking:** no. **Evidence:** [RF9](#rf9); `M14-probe-1.log`. In the audit this decision is [D18](./scale-audit.md#d18-should-a-node-answer-database-does-not-exist-or-should-the-routers-read-script-check-the-database-itself).

**Options.**

1. **`--strict` on the six SurrealDB compose services and in the deployment's unit** (recommended): the engine answers `The database '…' does not exist`, which M14's `fail_kind` already classifies as a link failure, so a read of a dropped database fails over instead of answering `[]`. *Trade-off:* strict mode makes a `USE` of a missing namespace or database an error everywhere — the `-init` services and a copy's build must create the database before any statement names it (the build does; `sweep_built`'s order against the switch is to be checked).
2. **A `_repl:state`-exists check at the head of the router's read script:** a copy without the row answers `behind` and fails over, in either mode. *Trade-off:* one guard more per read; M14's probe showed a guarded read already answers `behind` in default mode, so the check may matter for unguarded reads only.

**Affects:** nothing in flight (M14 is merged). **Does not affect:** every remaining unit.

<a id="r-d3"></a>

### R-D3. The dev shape's seeding rule, and a warning for `copies = 2`

**Status:** 🟢 Taken: option 1 (2026-12-21). **Relation:** Amends L4's Fix as written (no decision of the audit stands behind it). **Blocking:** no. **Evidence:** [RF14](#rf14); `L4.md`. In the audit this decision is [D19](./scale-audit.md#d19-the-dev-shapes-seeding-rule-and-a-warning-for-copies--2). The even-`copies` warning was left as L4's Fix left it: the Flow names it, the bullets do not, and option 1 does not add it.

**Options.**

1. **Keep the literal rule and document the procedure** (recommended): the shape seeds into an empty `repl_node`, or into a map whose pool `graph` holds no node but the dev shape's; "join the first graph node before the first `serve` start" goes into scale.md's replacement-and-join step (the last wave writes it). *Trade-off:* a deployment that joins only search nodes first still gets node 0 seeded.
2. **The stricter rule:** no non-dev node in *any* pool — one line in `dev_shape`. *Trade-off:* a deployment that joined search nodes first gets a graph pool with no node, and its first graph node must be joined before any set can be placed.

Apart from the rule: **warn on an even `copies`** (`graph_ack(2) = 2`, no fault tolerance) — a log line at `set_graph_copies` — or leave it as the Fix's text does.

**Affects:** nothing in flight. **Does not affect:** every remaining unit.

## The hold of R-D1

R-D1 was taken as option 3 on 2026-12-21. The hold is lifted. L13 is open again; its `fence_read_set` back-off follows H20, because both edit that function. The other nine L13 bullets do not wait. H20 is the RF1 unit: both halves of option 3, with H18's kept test and L20's later write. The merged units listed under R-D1 stay merged; H20 amends the edge.

Written on 2026-12-21, while the run is paused for the gateway's weekly limit (it resets 2026-12-25 14:09:30); the analysis takes effect at the resume. Had R-D1 been filed mid-run, the hold would have been:

| | units | what happens |
| --- | --- | --- |
| **Paused** (intersect R-D1) | L13 (by its `fence_read_set` bullet); the RF1 fix | not scheduled until R-D1 is taken; L13 reads `🟡 Paused (R-D1)` in the audit |
| **Resumed or continuing** (no intersection) | M12 (in flight, `.worktrees/M12` at `c64cc035`), H11 (in flight, `.worktrees/H11` at `37fd91a2`), L11 (after H11), L20F, L17, L21, L22; parked M15, L15 unchanged | the run continues at its width with these |
| **Out of the schedule** (merged) | C2, H9, H9R, H18, M20, L6, M25, L20 | listed under R-D1 for the user: revert, amend or keep |

No unit was paused in fact — the gateway limit paused everything first — and the analysis was written from the artifacts. Its cost at the resume: none, since L13 is the last code unit and waits for M12 anyway; the RF1 fix waits for the decision in any case.

## Summary

| id | proposed | kind | finding | found through |
| --- | --- | --- | --- | --- |
| [RF1](#rf1) | High | production | a claim that misses the only data-holding copy's state read restarts an `ack 1` 3-copy set on its two empty `joining` copies; the acknowledged history becomes `divergent` | H18 (2026-12-18), reproduced by L20 (2026-12-21); decision [R-D1](#r-d1), blocking |
| [RF2](#rf2) | Medium | production | `rederive_reachable` still takes the raw maximum of whichever copies answer | M25 |
| [RF3](#rf3) | Medium | production | a shard waiting in `rebuild_waiting` is not a health signal | M10 |
| [RF4](#rf4) | Medium | production | `admit_unseen` never admits an unseen copy behind the head | L9 |
| [RF5](#rf5) | Medium | production | `Layout::drop` leaves spawned lanes detached; a copy can be `lagging` and skipped between a read's return and the gate | H9, H9R |
| [RF6](#rf6) | Medium | production | a flip's copy whose open-time rebuild failed is `in_sync` on empty rows until the pump's retry | L6 |
| [RF7](#rf7) | Medium | production | `Mover::finish` marks a copy `in_sync` before its rederive, so the `lagging` exclusion does not bite there; `rederive_head` reads `down` nodes' copies | M25 |
| [RF8](#rf8) | Medium | production | reads and writes on an open socket to a paused node are unbounded | L8 |
| [RF9](#rf9) | Medium | production, deployment | the compose nodes run without `--strict`: a read of a dropped database answers `[]`, so M14's classification is live only under `--strict` | M14; decision [R-D2](#r-d2) |
| [RF10](#rf10) | Low | production | `park_set` and `switch_copy_databases` lock a set's copy rows in no order shared with the removal and the sweep | M21, M21F |
| [RF11](#rf11) | Low | production | a `joining` shard copy can be filled without a snapshot build and serve the set's own database name | L20 |
| [RF12](#rf12) | Low | production | `serve`'s exit expires `writer:{ws}` by name, not through a fence-checked release | L3 |
| [RF13](#rf13) | Low | hardening | a body parameter named like a guard variable is refused at the send; a rule in `accept_sql` would be the stronger form | M13 |
| [RF14](#rf14) | Low | design note | the dev shape seeds into an empty `repl_node` whatever joins first; `copies = 2` gets no warning | L4; decision [R-D3](#r-d3) |
| [RF15](#rf15) | Low | design note | the re-queued docs' projection in `serve` is the next board's; `wiki_sha` of a fresh re-queued row stays empty | M22 |
| [RF16](#rf16) | Low | test | `project_live` is red on the base in two timing-dependent phases | M2 |
| [RF17](#rf17) | Low | test | `monitor_live` fails on the base under load | H16 (the audit's *Timing dependent tests*) |
| [RF18](#rf18) | Low | test | `layout_live` failed 2 of 71 once with `key collision` on a fresh scratch, right after L12's merge; not reproduced since | L12 |
| [RF19](#rf19) | Low | test | L20's new H17 step in `third_node_live` flaked once in five runs | L20 |
| [RF20](#rf20) | Low | test | venus-graph's suites lack `required-features = ["fault"]`; `Router::testing_reset` is public in release builds | L9 |
| [RF21](#rf21) | Low | harness | the e2e harness leaks one anonymous Docker volume per run | 2026-12-14 |
| [RF22](#rf22) | — | document | `recon`'s `copies` and `coverage` are red on the documents; M5's paragraph owes a line | L4, M13 |
| [RF23](#rf23) | — | environment | `docker exec` at 15 s a call makes the `live` suite's TLS readiness loop take about ten minutes | M16, L16 |

## The findings

<a id="rf1"></a>

### RF1. A claim that misses the only data-holding copy's read restarts an `ack 1` set on its empty `joining` copies

**Where.** `Writer::load_set`'s claim (`fence_read_set`, the head election, `restarted`), `LaneCopy::catch_up`'s early return, D14's `promote_ack`, and `admit_unseen`'s escape in `writer.rs`.

**Seen.** On a 3-copy set at `ack 1` with two empty `joining` rows (nodes 4 and 5), a claim whose state read of node 0 takes longer than `PROBE_DIAL` elects head 0 as `restarted`. The empties' catch-up jobs return at once (`applied 0 >= job.to 0`) and mark them `in_sync` at (0, 0); `promote_ack` raises `ack` to 2 on them. A write started `down` (3 s) or more after the claim while node 0 is still silent hits `admit_unseen`'s escape — the `in_sync` empties count as "another target" — node 0 is left out, and the set restarts at lsn 1 on the two empties while node 0 still holds lsn 1..=5: the acknowledged history would be discarded as `divergent` when node 0 answers. The same claim reads the two empty answers as a restart and moves the epoch. H18's Results block named it first (its `hold_state` variant of `joining_copies_do_not_form_the_quorum`, kept in `git show e9a2ee4c:crates/venus-graph/tests/graph_copies.rs`, is a regression test); L20's probe reproduced it independently.

**Evidence.** `H18-regression-8.log`; `L20-probe-2.log`; the two units' rows in `99-integration.md`. **Decision:** [R-D1](#r-d1), blocking.

**Direction (not a decision).** Two shapes, to be decided together with C2, D14 and D15: an empty copy does not count as an `in_sync` member until a fill gave it rows (the early return `applied 0 >= job.to 0` must not promote it); or `admit_unseen`'s escape must not treat a copy `in_sync` at 0 as a target.

<a id="rf2"></a>

### RF2. `rederive_reachable` still takes the raw maximum of whichever copies answer

**Where.** `Mover::rederive_reachable` (`writer.rs`), run from one place: a catch-up whose source vanished mid-job, then `replay_tail`.

**Seen.** The same shape M25 fixed in `rederive_head`: whichever copies answer define the head, with no quorum and no state exclusion. M25's Where and Fix named `rederive_head` only, so it was left as is.

**Evidence.** `M25.md`, *Not done*.

**Direction.** The rule M25 gave `rederive_head` (a quorum of member answers, the claim's election, a disagreeing extra tail failed and repaired).

<a id="rf3"></a>

### RF3. A shard waiting in `rebuild_waiting` is not a health signal

**Where.** `Layout::open`'s best-effort `rebuild_queue` (M10), `rebuild_waiting()` (fault-only), `probe_set`, `pool_health`.

**Seen.** A shard whose queue could not be rebuilt (a slow commit copy at open, or a malformed `_layout_commit` entry that fails every retry) waits and answers `behind`; the condition is in the log and in the fault-only hook, not as yellow health with a reason, as M7's parked shard is. No issue of the audit covers it.

**Evidence.** `99-integration.md`, Findings (2026-12-15).

<a id="rf4"></a>

### RF4. `admit_unseen` never admits an unseen copy behind the head

**Where.** `admit_unseen`, `Mover::start` (`writer.rs`), since `e05918b0`.

**Seen.** `Mover::start` bails `unseen copy`, so a copy unseen at the claim and behind the head is never admitted by `admit_unseen`; its fill depends on another path. Recorded by L9's agent while reading; not measured.

**Evidence.** `L9.md`, findings kept.

<a id="rf5"></a>

### RF5. `Layout::drop` leaves spawned lanes detached; a copy can be `lagging` and skipped between a read's return and the gate

**Where.** `Layout::drop`; `resolve_quorum`'s read set and the write gate (`writer.rs`).

**Seen.** Two residuals H9Q/H9R left: the lanes a layout spawned stay detached after the layout is dropped (they end with their own timeouts), and a copy that turns `lagging` between a read's return and the gate is skipped as a target. Neither was reached by a fix.

**Evidence.** `H9R.md`; `99-integration.md`, Findings (2026-12-15).

<a id="rf6"></a>

### RF6. A flip's copy whose open-time rebuild failed is `in_sync` on empty rows until the pump's retry

**Where.** `Mover::start`'s no-source fallback, `LaneCopy::catch_up` at shard head 0, `place_set`'s restart of a `joining` copy (`writer.rs`).

**Seen.** `Mover::start`'s no-source fallback finishes a shard copy `in_sync` even when its `replay_tail` failed, and `catch_up` returns `Ok(0)` at shard head 0; through `place_set`'s restart of a `joining` copy, an epoch flip's copy whose open-time rebuild failed is `in_sync` on empty rows until the pump's retry. Not a regression (before L6 it was `in_sync` on empty rows the whole time); a possible follow-up.

**Evidence.** `L6.md`, finding kept.

<a id="rf7"></a>

### RF7. `Mover::finish` marks a copy `in_sync` before its rederive

**Where.** `Mover::finish` (`rederive_head_boxed`), `Mover::rederive_head`.

**Seen.** `finish` marks a copy `in_sync` before it calls `rederive_head_boxed`, so on that path a copy that was `lagging` is no longer left out when the rederive elects and an agreeing higher tip wins (C1 keeps the next lsn from being one that copy already holds). `rederive_head` also still reads the copies of `down` nodes (the claim leaves them out while the live members are a majority). Pre-existing; the write path is where M25's exclusion now bites.

**Evidence.** `M25.md`, *Not done*.

<a id="rf8"></a>

### RF8. Reads and writes on an open socket to a paused node are unbounded

**Where.** `run_body` (`link.rs`), a catch-up's `state_of` and `log_sizes` reads, `LaneCopy::send`'s body phase.

**Seen.** L8 bounded the dial (connect and sign-in) and kept a failure for a probe interval; the SDK's `query_timeout` never reaches the WebSocket engine (surrealdb 2.7 reads it in the local engines only), so a send or a read on an already-open socket to a paused node waits without end, as before. Not in L8's Fix text.

**Evidence.** `L8.md`, *Not done*; the fact about `query_timeout` is for scale.md.

<a id="rf9"></a>

### RF9. The compose nodes run without `--strict`: a read of a dropped database answers `[]`

**Where.** `docker-compose.yml` (the six SurrealDB services), `router.rs::fail_kind` (M14's `database_missing`), `Router::read_set`.

**Seen.** In the engine's default mode `USE` does not check the database and the statement runs on an empty database defined for it alone: a read that reaches a copy whose database was just dropped answers `[]` (an unguarded read) or `behind` (a guarded one, which fails over). The `The database '…' does not exist` sentence is the strict mode's, so M14's classification is pinned by its unit test on the probed text and is live only under `--strict`; it is the delayed drop of the previous database (M14's second half) that covers the map-reload window in default mode. Whether production nodes run `--strict` was not checked beyond the compose file.

**Evidence.** `M14-probe-1.log`; `M14.md`, *Not done*. **Decision:** [R-D2](#r-d2).

**Direction.** `--strict` on the nodes, or a `_repl:state`-exists check in the router's read script, so the router sees a missing database in default mode too.

<a id="rf10"></a>

### RF10. `park_set` and `switch_copy_databases` lock a set's copy rows in no shared order

**Where.** `store::park_set` (one UPDATE, a Bitmap Heap Scan: physical order), `store::switch_copy_databases` (a refill: `built` order), against `store::remove_copy_row` and `store::set_copy_positions` (now `FOR UPDATE … ORDER BY node_id`).

**Seen.** A lock cycle between the sweep and the removal was possible in theory; M21F ordered the sweep. The two other writers keep the same theoretical relation to the removal and the ordered sweep: Postgres detects a cycle after `deadlock_timeout` (1 s) and aborts one transaction; the callers only log. Not measured.

**Evidence.** `M21F.md`, *Not done* (with the plans printed by its test).

**Direction.** The same pre-lock, in `node_id` order, before the two statements; M21F's test shape is reusable.

<a id="rf11"></a>

### RF11. A `joining` shard copy can serve the set's own database name

**Where.** `build_copy`'s snapshot build and the fill of a `joining` copy (`layout.rs`), `rejoin_without_wipe` (`third_node.rs`, L20).

**Seen.** A `joining` shard copy can be filled without a snapshot build and serve the set's own database name (`database` NULL); on a machine re-joined without a wipe that is the name the old id may have served too (`L20-regression-9.log`: the re-joined machine serving the old name with the old rows). Harmless when the histories agree, which is all the scenario could show.

**Evidence.** `L20.md`, *Found, not changed*.

<a id="rf12"></a>

### RF12. `serve`'s exit expires `writer:{ws}` by name

**Where.** `Served::shutdown` (`project.rs`, L3), `store::release_lease`.

**Seen.** The exit path expires `writer:{ws}` with `Cluster::expire_lease` under an `is_stopped()` guard, not through the fence-checked `release_lease` (`Layout` does not expose its fence; surrealastic was outside L3's files). The remaining window — a lease this writer lost in the instant before the stop could be expired while another holder has it — is closed by the fence protocol at that holder's next renew. The proper home is a `Layout` method that releases with its own fence.

**Evidence.** `L3.md`, *Not done*.

<a id="rf13"></a>

### RF13. A body parameter named like a guard variable

**Where.** `guard.rs::script` (`BOUND_BY_THE_GUARD`), `body.rs::accept_sql`.

**Seen.** A body parameter named like one of the guard's bound variables would be bound after the guard's and overwrite it; M13 refuses such a name (and any name that is not an identifier) at the send. A rule in `accept_sql` ("a parameter is `p<n>`") would be the stronger form.

**Evidence.** `M13.md`, findings kept.

<a id="rf14"></a>

### RF14. The dev shape's seeding rule and `copies = 2`

**Where.** `allocation.rs::dev_shape` (L4), `graph_copies_pool`.

**Seen.** The rule is the audit's literal text ("the `graph` pool has no non-dev nodes"): a deployment that joins only search nodes before its first `serve` start still gets node 0 seeded into the empty graph pool — the documented procedure (join the first graph node first) avoids it; the stricter "no non-dev node in any pool" is a one-line change of `dev_shape`. And `copies = 2` (`ack = 2`, no fault tolerance) gets no warning: the audit's Fix names it in the Flow, not in its bullets.

**Evidence.** `L4.md`, *Not done*. **Decision:** [R-D3](#r-d3).

<a id="rf15"></a>

### RF15. The re-queued docs' projection is the next board's

**Where.** `GraphOwner::requeue`, `jobs::claim_sha_job`, `serve`'s loop (M22).

**Seen.** `lost` now hands the lost items to `serve`, which merges them into `graph_jobs.dirty_doc_ids`; the row stays `pending` for a holder that projects them. Production projection of those docs (the extraction of `dirty_doc_ids` in `serve`) is the next board's. `wiki_sha` of a fresh re-queued row stays `''` (`last_flushed` holds a `git_sha` per doc, not a wiki sha); `requeue` leaves `attempts` and `last_error` as it finds them; there is no full-reconcile column (the rule is the claim's).

**Evidence.** `M22.md`, *Not done*.

<a id="rf16"></a>

### RF16. `project_live` is red on the base

**Where.** `crates/venus-graph/tests/project.rs` (`:278` "Graph not acked", `:346` "graph copy did not come back").

**Seen.** Red since at least `00ee118b` (2026-12-13) in two timing-dependent phases. An interleaved A/B (three runs each, `logs/ab-project-*.log`) showed the failure is not commit-dependent: a tree that passed whole two days earlier failed three of three. Points at the environment or the machine (Docker restarted since) rather than a merge; the suite is not a merge gate and every merge record says so. The two phases are still to be attributed (on `:346`, which copy state is stuck after the restart; on `:278`, which write puts the extra lsn on shard 0 in the pause window).

**Evidence.** `99-integration.md`, Findings (2026-12-14).

<a id="rf17"></a>

### RF17. `monitor_live` fails on the base under load

**Where.** `crates/venus-graph/tests/monitor.rs` (`suspect` before three missed probes: `:188`; `still down`: `:229`).

**Seen.** `SUSPECT_AFTER = 3` consecutive misses with each probe bounded at `PROBE_DIAL` (400 ms): on a loaded machine a healthy node's probe exceeds the bound and the suspect write comes sooner than the test's pause allows. A monitor weakness under load and a fragile test; the audit's *Timing dependent tests* row (`monitor.rs suspect`) and L13's cadence bullet are its nearest issues. Red at its baseline in every run of 2026-12-20/21.

**Evidence.** `logs/H16-bisect-orig.log`, `H16-bisect-base.log`; `99-integration.md` (2026-12-12 16:40).

<a id="rf18"></a>

### RF18. `layout_live` failed once with `key collision` on a fresh scratch

**Where.** `crates/surrealastic/tests/layout_live.rs` (`a_gone_reference_abandons_the_tip`, `a_catch_up_stops_when_its_node_goes_down`), `layout.rs::push_item`'s guard (`$have != NONE AND $have != $p_item`).

**Seen.** On the base right after L12's merge (`L12-merge-2.log`, 2026-12-20 20:18): two tests failed at the first write of a fresh scratch (`s{stamp()}{shard}`, unique per scratch) with `key collision` — `_layout_item:0` held another item in a database just created. The message occurs in no earlier log of the run. An interleaved A/B (`d082a9de` against `564d91b7`): the two tests filtered 3/3 green on both sides, the whole suite 71/71 twice on both sides — the L12 code has passed the whole suite three more times since. Not reverted; the mechanism is unexplained. If it recurs it is a follow-up on L12's apply path (`drain_queue`'s `mem::take`, items by value).

**Evidence.** `logs/ab-keycoll-*.log`, `logs/ab-keycoll.out`, `ab-keycoll-whole-*.log`; `99-integration.md`, Findings (2026-12-20).

<a id="rf19"></a>

### RF19. L20's new H17 step is flaky

**Where.** `crates/venus-graph/tests/third_node.rs::third_node_live::drain_below_copies_zones` (`:734`, the `held.len() == 2` assertion after the drain).

**Seen.** One failure in five whole runs on the first base run after L20's merge (`L20-merge-2.log`: `search:third…:1:1 runs on ["5"]`, one copy instead of two); the re-run passed. The step's wait after the drain is to harden — the follow-up unit L20F is in the run's plan.

**Evidence.** `L20-merge-2.log`, `L20-merge-3.log`.

<a id="rf20"></a>

### RF20. venus-graph's suites lack `required-features`; `Router::testing_reset` is public in release builds

**Where.** `crates/venus-graph/Cargo.toml` (the `[[test]]` entries), `router.rs::testing_reset`.

**Seen.** Since L9 gated the test-only `Router` hooks under `fault`, the suites `query` and `enqueue` fail to compile without the feature (41 E0599 in a feature-less `--all-targets` check, pre-existing as a gap); `required-features = ["fault"]` on the suites would turn that into a skip. `Router::testing_reset` is also public in release builds.

**Evidence.** `L9.md`, findings kept; `M18-merge-2.log` (the orchestrator's own command without the feature).

<a id="rf21"></a>

### RF21. The e2e harness leaks one anonymous Docker volume per run

**Where.** `crates/surrealastic/tests/recover.rs` (`remove_pg`'s atexit hook, the pre-run `docker rm -f`), `layout_live.rs`, `live.rs`, and the venus-graph suites' throwaway Postgres helpers.

**Seen.** `docker run postgres:16` gives each throwaway Postgres an anonymous data volume (about 43 MB); the harness removes the container without `-v`, so the volume stays: 1 479 were dangling on 2026-12-14 (about 60 GB) and 751 were removed on 2026-12-21. The run's `restore.sh` removes the throwaway Postgres with `docker rm -f -v`; the harness itself still leaks.

**Evidence.** `99-integration.md` (2026-12-14, 2026-12-21).

<a id="rf22"></a>

### RF22. Document debts the fixes left

- `crates/venus-graph/tests/recon.rs` (the documents' assertion suite) is red on the base: `copies` at `recon.rs:203` ("scale.md must not name a leader copy or a promotion" — `names_leader` reads scale.md's D14 wording "the writer promotes `ack`" at :105 and "promoted once two copies are `in_sync`" at :666 as a leader promotion) and `coverage` at `:290` ("### 10. step-recover must test | Divergent" — plan.md's step 10 holds the `[7 Divergence]` link row and no `| Divergent` scenario row). Both are lines the audit's last wave and spec-sync owe; the suite goes green when they are written, or `names_leader` is loosened if the wording is kept (`L4-e2e-10.log`).
- M5's paragraph owes a line: `FIRST_BODY_STATEMENT`'s index arithmetic assumes one result per statement, and on 2.7.0 a transaction reports two results for the whole guarded script, so a body error's index never reaches the body's range and the classification falls through to `SendError::from(err)`, a body error, as M5 intends (`M13.md`).

<a id="rf23"></a>

### RF23. `docker exec` at 15 s a call on this machine

**Where.** The machine's Docker daemon, not the repository.

**Seen.** On 2026-12-21 `docker exec` took 15 s per call (0.1 s normally), so the `live` suite's `tls` readiness loop (40 × (`docker exec` + 0.5 s)) took about ten minutes (the same slowness L16 recorded on 2026-12-18); `sample` showed the test in `live::docker → Command::output`. Other projects' containers (`max-bot`'s `web-gateway`, `identity`, `core`) had been restart-looping for fifteen hours and the daemon held more than seven hundred volumes. Nothing of theirs was touched; the run's agents were told not to read that loop as a hang before its own bound.

**Evidence.** `logs/M16/stall-1/`; `99-integration.md`, Stalls (2026-12-21 02:42).

## How to take them further

**Decisions first.** R-D1 is taken as option 3 (2026-12-21): L13 is open, and H20 is the RF1 unit (both halves, H18's kept test and L20's later write). R-D2 is taken as option 1: `--strict` on the six compose services and in the deployment's unit; the code change is M33. R-D3 is taken as option 1: the literal seeding rule stays, and the join-the-first-graph-node procedure is written in scale.md. The even-`copies` warning stays as L4's Fix left it.

**Follow-up units that need no decision** (one shape each; the run can brief them as units of their own under their RF id, [§13.5](../../../../.claude/skills/implement-fixes/reference.md#13-findings-and-refound-decisions)): RF2 (`rederive_reachable` under M25's rule), RF10 (the same `node_id`-ordered pre-lock in `park_set` and `switch_copy_databases`; M21F's test shape), RF12 (a `Layout` release method with its own fence), RF19 (L20F, already in the plan), RF21 (the harness's `docker rm -f -v`), RF20 (`required-features` on the suites).

**Follow-up rereview (2026-12-23):** [scale-audit-rereview1.md](./scale-audit-rereview1.md) re-read RF3, RF4, RF5, RF6, RF7, RF8, RF11, RF13, RF15 against the code and the specs. D20 (RF3) and D21 (RF8) were auto-takeable and are taken in the audit. The other seven need no decision. All nine are issues of the audit, on their related waves. **Test hygiene:** RF16, RF17, RF18. **The audit's last wave and spec-sync:** RF22. **The machine's:** RF23.

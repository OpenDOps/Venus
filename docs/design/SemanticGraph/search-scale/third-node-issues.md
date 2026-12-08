# Third node and placement review

> **Merged (2026-12-06).** This file's findings are merged into [scale-audit.md](./scale-audit.md), which is the record to work from. This file stays as the record of its own run; its old ids map to the merged ids through the [merged issue index](./scale-audit.md#merged-issue-index).


This review covers the code that [plan.md](./plan.md#12-step-third-node) step 12 added (2026-12-04): the third search node (`surreal-search-2`), `repl_node_seq` and `removed` state, rendezvous join, delayed replacement, draining, and copy removal. The rules are in [scale.md](../scale.md): placement, replacement and join, failure detection, and Postgres tables.

Code is referenced by function name in [layout.rs](../../../../crates/surrealastic/src/layout.rs), [writer.rs](../../../../crates/surrealastic/src/writer.rs), [store.rs](../../../../crates/surrealastic/src/store.rs), [place.rs](../../../../crates/surrealastic/src/place.rs), [monitor.rs](../../../../crates/surrealastic/src/monitor.rs), [cluster.rs](../../../../crates/surrealastic/src/cluster.rs), [main.rs](../../../../crates/venus-graph/src/main.rs), [docker-compose.yml](../../../../docker-compose.yml), and [third_node.rs](../../../../crates/venus-graph/tests/third_node.rs). Issues marked **Live** happen with default `REPL_PLACE=1` today. **Latent** issues need multiple workspaces, concurrent operators, or a later step.

All nine step 12 scenarios pass (`cargo test -p venus-graph --test third_node`). This review traced the code statically without re-running the live suite. The core rules hold (rendezvous homes, replacements after the delay, removal gated on successors being `in_sync`, monotonic `repl_node_seq` ids); the issues below are gaps, races, and performance problems that remain.

**Revalidated (2026-12-04).** Every finding was rechecked against the code and holds. Changes from the first pass:

- **H3** is lowered from High to Medium. The stray `joining` row is removed once `ready` turns true. It stays only while a wanted copy is stuck `failed` or `refused`.
- **H1** is broader than first written. The `repl_map` triggers are `FOR EACH STATEMENT`, so a `repl_copy` UPDATE that changes no rows still sends `NOTIFY`.
- **C1** has one nuance. A stale writer reads the same Postgres rows, so it usually computes the same `wanted` as the new writer, and the database drop needs a race. Its unfenced `lagging` writes from `probe_set` need no race.
- **H4** has the same root cause and fix as [graph-copies-review H4](./graph-copies-review.md#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish), so it is tracked as one fix.
- **L2, L3, and L7** need only a doc note or a log line, not a behavior change.

**Progress (2026-12-04).** Open: C1, H1, H2, H3 (now Medium), H4, M1–M3, L1–L7. Open decisions: D1–D3.

## Decisions

Decisions to make before implementing the fixes below. All decisions are **Open**; the recommended option is listed first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-what-happens-when-a-writer-loses-its-lease-in-serve) | What should `Layout` and `serve` do once `writer.is_stopped()` is true? | Exit `Layout` tasks on `is_stopped()`, drop the dead layout in `serve`, and reconcile/re-claim periodically (recommended) · Only exit tasks on `is_stopped()` and keep the dead layout until restart | [C1](#c1-placement-and-probe-act-on-a-dead-writer) | Open |
| [D2](#d2-draining-when-fewer-than-copies-zones-remain) | Should draining remove a copy when no spare zone exists to preserve `set.copies`? | Refuse removal (keep the copy on the draining node and warn) unless forced via `remove_node` (recommended) · Remove the copy anyway as long as `ack` copies remain `in_sync` | [H2](#h2-draining-below-copies-zones-silently-shrinks-redundancy) | Open |
| [D3](#d3-when-a-joining-copy-snapshots-versus-replays) | How should a `joining` copy at `applied_lsn = 0` be filled? | Snapshot when `to > REPL_CATCHUP_BATCH` (or always for `joining` when `to > 0`), replay below that (recommended) · Keep replay-until-trimmed and update docs to match | [H4](#h4-joining-and-replacement-copies-replay-instead-of-snapshotting-and-grace-window-stacks) | Open |

### D1. What happens when a writer loses its lease in `serve`

**In one sentence.** Once a writer's lease has moved to another process, the old `Layout` in `serve` should notice, stop every background task, throw itself away, and let `serve` try to claim that workspace again later — instead of keeping a dead layout alive running placement and probes against Postgres and SurrealDB until restart.

**Surrounding context & data flow.** Two mechanisms protect the cluster: the **fence** protects the data log (copies reject guarded writes from a lower fence), while the **lease** protects the Postgres map (`repl_copy.state`, membership) and out-of-band `REMOVE DATABASE` drops. When P2 takes `writer:{ws}` from P1, P1's `spawn_renew` (or a `Fenced` reply) sets `Writer.stopped = true`. Every *data* path checks `stopped`, so writes stop — but `Layout` has its own `stop` flag set only in `Drop`, and `serve` keeps `held` layouts alive forever without checking `is_stopped()`.

| Dead layout task | Today after `writer.stopped = true` | Outcome |
| --- | --- | --- |
| `pump` | `writer.write(shard)` → `writer stopped` every 200 ms | Harmless spin while queue is non-empty |
| `probe`, `watch` | `mark_down` → `set_copy_state("lagging")`; catch-up bails | Unfenced map write; overwrites `in_sync` that P2 just wrote |
| `sweep` | `set_copy_position` is lease-fenced → 0 rows | Harmless |
| `place` | `add_joining_copy`, `remove_copy_row` (unfenced), `remove_database` (destructive) | Races P2 on `joining` rows and can drop a live database under P2 |

```mermaid
sequenceDiagram
    participant P1 as P1 serve
    participant PG as repl_lease
    participant P2 as P2 serve
    P2->>PG: claim writer:ws → fence 8
    P1->>PG: renew → no row → stopped = true
    Note over P1: Recommended: Layout tasks exit; serve drops the layout
    loop every 3 s (standby)
        P1->>PG: open_writer_with → None (P2 holds it)
    end
    Note over P2: P2 dies; lease expires after 10 s
    P1->>PG: open_writer_with → fence 9
    Note over P1: P1 is the writer again; claim_job resumes
```

**Options.**

- **Exit `Layout` background tasks on `is_stopped()`, expose `Layout::is_stopped()`, and have `serve` drop stopped layouts and retry claim every renew interval (recommended).** Closes C1's safety hole (backed by M1/M2 SQL fencing against TOCTOU) and makes two-process HA symmetric: a standby that lost or never held a lease actually takes over when the active holder dies, matching [README.md](./README.md#running-venus-graph-serve). Re-claims should run per workspace so a graph quorum wait ([graph-copies H2](./graph-copies-review.md#h2-quorum-wait-blocks-layoutopen-and-delays-router-and-monitor-in-serve)) cannot block other wikis or `claim_job`.
- **Only exit `Layout` tasks on `is_stopped()`, with no reconcile loop in `serve`.** Smaller change inside `surrealastic` and fully fixes C1's safety half, but leaves the workspace permanently unwritable on that process until restart (one-shot failover in HA).

**Impact.** Adds one failed `claim_lease` per unheld workspace every 3 s (same class as renew, never on the per-write or per-read path). Lease semantics, fences, router, and monitor do not change; Option B is a strict subset of Option A so task-exit + SQL fencing can land first and `serve` reconcile second.

---

### D2. Draining when fewer than `copies` zones remain

**In one sentence.** Draining a node must not silently drop a replica set below its configured `copies` when no spare zone can host a replacement.

**Surrounding context & data flow.** `homes(set_id, set.copies, &members)` filters out `draining` and `removed` nodes. When an operator drains a node in a cluster with no spare zone (for example, draining 2 of 3 search nodes with `copies = 2`, or draining 1 of 3 graph nodes with `copies = 3`), `homes` returns fewer than `set.copies` nodes. Today `place_set` computes `ready` only over that shrunk `wanted` list (`wanted.iter().filter(|n| !replaced(n)).all(in_sync)`), which is already `true` on the remaining copies — so `place_set` deletes the draining copy immediately with no successor.

```mermaid
flowchart LR
    D["drain_node(N) when spare zones = 0"] --> H["homes() returns k < set.copies"]
    H -->|"Today: ready checks only<br/>the k remaining copies → true"| R1["Draining copy deleted;<br/>set runs permanently at k < copies<br/>(can drop graph below ack)"]
    H -->|"Recommended: require<br/>in_sync count >= set.copies"| R2["Draining copy kept + warning;<br/>operator adds node or uses remove_node"]
```

**Options.**

- **Block copy removal on a `draining` node if removing it would drop the set below `set.copies` `in_sync` copies, and log a warning (recommended).** Honors [plan.md step 12](./plan.md#12-step-third-node) ("Do not: Remove a copy before its successor is `in_sync`"), prevents accidental double-drain outages, and still lets an operator force-remove a dead node via `remove_node`.
- **Allow draining down to `ack` copies (status quo allows down to 1 copy regardless of `ack`).** Lets an operator drain a node in a constrained cluster without adding a replacement first, at the cost of silently losing redundancy (or halting `ack > 1` graph writes if two nodes are drained).

**Impact.** Normal drains with a spare zone (like step 12's 3-node search cluster draining 1 node) behave identically. Constrained drains fail safe instead of shrinking the replica set.

---

### D3. When a `joining` copy snapshots versus replays

**In one sentence.** An empty `joining` copy (`applied_lsn = 0`) should initialize via `/export` + `/import` snapshot plus tail catch-up once the source is more than one batch ahead, instead of replaying up to a million historical log rows one transaction at a time.

**Surrounding context & data flow.** Both step 12 (search node join and delayed replacement) and step 13 (1-to-3 graph scale-up) call `Layout::place_set` → `add_joining_copy` → `writer.start_catch_up` with `rebuild: false`. Inside `LaneCopy::catch_up`, a snapshot is triggered *only* when the source's `_repl_log` range read returns empty (i.e. lsn 1 was already trimmed). Because search sets retain up to `REPL_LOG_RETAIN = 1M` entries (24 h) and graph sets are never trimmed before step 14, almost every join and replacement replays the full history transaction by transaction over WebSocket — rewriting superseded versions of every doc repeatedly and blocking on a single lane.

```mermaid
flowchart LR
    J["New joining copy (applied = 0,<br/>head = 500 000, log untrimmed)"] -->|"Today: rebuild = false"| R1["Replays 500 000 txns sequentially<br/>(never snapshots while lsn 1 exists)"]
    J -->|"Recommended: to > REPL_CATCHUP_BATCH"| R2["GET /export + POST /import at L0<br/>then replay only L0+1..=head"]
```

**Options.**

- **Snapshot whenever `applied == 0` and `to > REPL_CATCHUP_BATCH` (or always for `joining` when `to > 0`), replay below that (recommended).** Matches [plan.md step 12](./plan.md#12-step-third-node) and [scale.md — replacement and join](../scale.md#replacement-and-join) ("filled by snapshot from an in-sync copy plus catch-up"), respects `REPL_MAX_BUILDS_PER_NODE`, and fixes [graph-copies H4](./graph-copies-review.md#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish) with the same change.
- **Keep replay-until-trimmed and update the docs.** Avoids snapshot temp-file and build-slot overhead on small/medium logs, but makes joining and replacement O(history) on active wikis.

**Impact.** One change in `LaneCopy::catch_up` closes both step 12 H4 and step 13 H4. Fresh or small wikis (`head <= REPL_CATCHUP_BATCH`) still take the fast replay path without an HTTP export.

---

## Issues

| # | Severity | Issue | When | Decision | Status |
| --- | --- | --- | --- | --- | --- |
| [C1](#c1-placement-and-probe-act-on-a-dead-writer) | Critical | Placement and probe act on a dead writer | Live | [D1](#d1-what-happens-when-a-writer-loses-its-lease-in-serve) | Open |
| [H1](#h1-place_all-storms-postgres-on-every-notify-repl_map-and-stalls-on-serial-drops) | High | `place_all` storms Postgres on every `NOTIFY repl_map` and stalls on serial drops | Live | — | Open |
| [H2](#h2-draining-below-copies-zones-silently-shrinks-redundancy) | High | Draining below `copies` zones silently shrinks redundancy | Live | [D2](#d2-draining-when-fewer-than-copies-zones-remain) | Open |
| [H3](#h3-unwanted-joining-rows-are-never-garbage-collected) | Medium (was High) | Unwanted `joining` rows are never garbage-collected | Live | — | Open |
| [H4](#h4-joining-and-replacement-copies-replay-instead-of-snapshotting-and-grace-window-stacks) | High | Joining and replacement copies replay instead of snapshotting, and grace window stacks (one fix with [graph-copies H4](./graph-copies-review.md#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish)) | Live | [D3](#d3-when-a-joining-copy-snapshots-versus-replays) | Open |
| [M1](#m1-add_joining_copy-and-remove_copy_row-are-unfenced-in-postgres) | Medium | `add_joining_copy` and `remove_copy_row` are unfenced in Postgres | Live | — | Open |
| [M2](#m2-database-removal-is-unfenced-and-skips-the-copy-build-lock) | Medium | Database removal is unfenced and skips the copy build lock | Live | — | Open |
| [M3](#m3-remove_copy_rows-never-the-last-copy-subquery-races-under-read-committed) | Medium | `remove_copy_row`'s "never the last copy" subquery races under `READ COMMITTED` | Latent | — | Open |
| [L1](#l1-remove_copy-drops-the-lane-while-catch-up-is-in-flight) | Low | `remove_copy` drops the lane while catch-up is in flight | Live | — | Open |
| [L2](#l2-drained_nodes-marks-an-empty-draining-node-removed-on-the-first-tick) | Low | `drained_nodes` marks an empty `draining` node `removed` on the first tick | Live | — | Open |
| [L3](#l3-nodestateparse-silently-maps-unknown-text-to-down) | Low | `NodeState::parse` silently maps unknown text to `Down` | Latent | — | Open |
| [L4](#l4-probe_node-reads-one-arbitrary-database-and-treats-does-not-exist-as-healthy) | Low | `probe_node` reads one arbitrary database and treats "does not exist" as healthy | Live | — | Open |
| [L5](#l5-place_set-recomputes-ranking-twice-per-set-per-pass) | Low | `place_set` recomputes `ranking` twice per set per pass | Live | — | Open |
| [L6](#l6-test-coverage-gaps-in-third_node-and-compose) | Low | Test coverage gaps in `third_node` and `compose` | Live | — | Open |
| [L7](#l7-reallocate_delay-can-start-late-when-listen-repl_map-is-blocked) | Low | `reallocate_delay` can start late when `LISTEN repl_map` is blocked | Latent | — | Open |

## Fix order

1. **C1**, **M1**, and **M2.** Stop dead writers from mutating `repl_copy` or dropping databases, and fence `add_joining_copy`, `remove_copy_row`, `set_copy_state`, and database drops on the lease fence. This is the same root cause as [graph-copies-review C1](./graph-copies-review.md#c1-empty-or-joining-copies-count-as-the-takeover-quorum-and-can-discard-acked-history): acting without the lease or the quorum.
2. **H1.** Stop the `NOTIFY repl_map` query storm and move best-effort database drops off the placement loop.
3. **H2.** Guard draining against removing a copy when `wanted.len() < set.copies`.
4. **H4.** Snapshot empty `joining` copies above a small threshold so scale-up and replacement do not replay full logs. This is one change with graph-copies H4.
5. **H3.** Garbage-collect unwanted `joining` rows before the `ready` gate. A stale writer's stray rows (C1) are the main source until C1 is fixed.
6. **M3.** Lock `repl_copy` rows for the set in `remove_copy_row` so concurrent deletes cannot remove the last copy.
7. **L1–L7.** Minor cleanup, logging, ranking reuse, and test coverage.

---

## C1. Placement and probe act on a dead writer

**Severity:** Critical. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** [scale.md — roles](../scale.md#roles) ("Writer: Never writes without the lease"), [scale.md — replacement and join](../scale.md#replacement-and-join). Code: `Layout::open` (`place`, `probe`, `sweep`, `pump` tasks), `Layout::place_set`, `Layout::probe_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `store::add_joining_copy`, `store::remove_copy_row` in [store.rs](../../../../crates/surrealastic/src/store.rs); `main` in [main.rs](../../../../crates/venus-graph/src/main.rs).

**Flow.**

1. Process P1 holds `writer:{ws}` and runs `Layout` with five background tasks (`pump`, `probe`, `sweep`, `place`, `watch`).
2. P1 stalls past its 10 s lease; process P2 claims `writer:{ws}` with `fence + 1`. P1's `spawn_renew` sees `Ok(None)` and sets `writer.stopped = true`.
3. `Layout`'s `stop` flag is only set in `Drop for Layout`. `venus-graph serve` stores `served.layouts` for the lifetime of the process and never checks `writer.is_stopped()` (`grep` finds zero callers of `is_stopped()` outside tests).
4. P1's `place` task keeps waking on `place_kick` (from `watch_nodes`) and on the probe timer while any node is `down`.
5. `place_set` runs against Postgres with no lease check:
   - Calls `store::add_joining_copy`, inserting `joining` rows and spawning lanes on P1's stopped writer. P1's `start_catch_up` fails at the first batch with `writer stopped`, while the `INSERT` fires `NOTIFY repl_map`, waking P2's placement to race on the same copy.
   - Worse, if P1 had decided a copy is unwanted before stalling (or computes a stale `wanted` set), P1 calls `store::remove_copy_row` and `remove_database` — deleting a `repl_copy` row and running `REMOVE DATABASE IF EXISTS` on a database P2 is actively serving.
6. P1's `probe_set` also never checks `writer.is_stopped()`, continuing to call `mark_down` → `force_lagging` → `store::set_copy_state(..., "lagging")` against Postgres, fighting P2's `in_sync` writes.

**Revalidation note.** P1 reads the same `repl_node` and `repl_copy` rows as P2, so its `wanted` usually matches P2's. The removal in step 5 needs P1 to act on a snapshot taken before a change, such as a node coming back or a copy reaching `in_sync`. Step 6 needs no race: any node P1's own probe cannot reach is marked `lagging` in Postgres on every tick.

```mermaid
sequenceDiagram
    participant P1 as Old serve P1 (stopped, fence 5)
    participant PG as Postgres (repl_copy)
    participant P2 as New serve P2 (active, fence 6)
    participant N3 as :28733
    Note over P2: P2 takes writer:{ws} (fence 6); P1 sets writer.stopped = true
    Note over P1: Layout tasks keep running (stop is only set on Drop)
    PG-->>P1: NOTIFY repl_map
    P1->>PG: add_joining_copy / remove_copy_row (unfenced!)
    P1->>N3: REMOVE DATABASE IF EXISTS (unfenced!)
    P1->>PG: set_copy_state("lagging") from probe_set
    Note over P2,N3: P2's active copy is marked lagging or dropped under it
```

**Fix.**

1. Check `inner.writer.is_stopped()` at the top of every `Layout` background loop (`place`, `probe`, `pump`, `sweep`, `watch`) and exit the task immediately when `true`. Also return early in `place_set` and `probe_set` if `self.writer.is_stopped()`.
2. Fence `store::add_joining_copy`, `store::remove_copy_row`, and `store::set_copy_state` on `repl_lease` (`holder`, `fence`, `lease_until > now()`), as `switch_copy_databases` already does (see M1).
3. In `venus-graph serve`, detect stopped layouts (expose `Layout::is_stopped()`), drop them, and periodically attempt to re-claim leases (see D1).

**Trade-offs.** Adding a lease-existence check to `repl_copy` mutations adds one primary-key lookup on `repl_lease` per state/membership transition (never on the per-write or per-read path).

**Decision:** [D1. What happens when a writer loses its lease in `serve`](#d1-what-happens-when-a-writer-loses-its-lease-in-serve).

---

## H1. `place_all` storms Postgres on every `NOTIFY repl_map` and stalls on serial drops

**Severity:** High. **When:** Live (amplified with multiple workspaces and shards). **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `Layout::open` (`place` task), `Inner::apply_nodes`, `Inner::place_all`, and `Inner::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `run_map_watch` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs).

**Flow.**

1. Every `INSERT`/`UPDATE`/`DELETE` on `repl_node`, `repl_set`, `repl_copy`, or `layout_db` fires `NOTIFY repl_map` (`store.rs`). The triggers are `FOR EACH STATEMENT`, so a statement that changes no rows notifies too. For example, `set_copy_state` filters `state <> $3` and still notifies when the state is unchanged.
2. `run_map_watch` wakes on every notice (even a copy-state change on an unrelated wiki), runs `load_node_ages`, and broadcasts a new `NodeSnap` to every `Layout` in the process.
3. `watch_nodes` calls `apply_nodes`, which calls `self.place_kick.notify_one()` **unconditionally**, even when zero `repl_node` rows changed state.
4. For every set of every workspace, `place_all` runs `place_set` serially:
   - 3 Postgres queries per set (`load_set`, `pool_nodes`, `load_copies`) — `3 * sets * workspaces` queries on every single `repl_map` notice.
   - Any `add_joining_copy` or `remove_copy_row` inside `place_set` triggers *another* `NOTIFY repl_map`, causing another full sweep across all layouts (feedback amplification).
   - When a copy is removed, `place_set` awaits `remove_database` and `built_databases` inline (`cluster.conn` has an 8 s query timeout and no short `PROBE_DIAL` bound). If the removed node is paused or unreachable (e.g., `remove_node` on a dead host whose TCP packets drop), `place_all` stalls for 16+ seconds per removed copy before processing the next set or reacting to another node failure.

`Notify` merges kicks, so passes do not queue up without limit. Each burst of notices still costs one full serial pass over every set of every layout.

**Fix.**

1. Make the `repl_map` triggers `FOR EACH ROW` with a `WHEN (OLD IS DISTINCT FROM NEW)` guard, or skip `NOTIFY` when no rows changed, so an UPDATE that changes nothing sends no notice.
2. In `apply_nodes`, only notify `place_kick` when a node's state or membership actually changed, or when `repl_set` / `repl_copy` changed for this layout's sets (pass the `NOTIFY` table payload or compare `NodeSnap` rows before kicking).
3. In `place_all`, load `pool_nodes` once per pool instead of once per set.
4. Cache the last `(set.copies, set.ack, pool_nodes_digest)` and skip `place_set` when nothing changed and no copy is `joining` or unwanted.
5. Spawn best-effort `remove_database` / `built_databases` cleanup in a bounded background task (with a short dial timeout like `PROBE_DIAL`) so a dead or paused node never stalls placement for other sets.

**Trade-offs.** Background cleanup means a removed node's database may take a moment longer to disappear on disk; tests that inspect databases immediately after removal already poll via `wait_for`, or only check `repl_copy`.

---

## H2. Draining below `copies` zones silently shrinks redundancy

**Severity:** High. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** [plan.md step 12](./plan.md#12-step-third-node) ("Do not: Remove a copy before its successor is `in_sync`"), [scale.md — replacement and join](../scale.md#replacement-and-join). Code: `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs) and `homes` / `ranking` in [place.rs](../../../../crates/surrealastic/src/place.rs).

**Flow.**

1. Suppose a 3-node search cluster (`copies = 2`) has two nodes drained at once, or a 3-node graph cluster (`copies = 3`, `ack = 2`) has one node drained with no 4th graph node present.
2. `homes(set_id, set.copies, &members)` excludes `draining` and `removed` nodes. With only `k < set.copies` eligible zones left, `homes` returns only `k` nodes (e.g., 1 search node, or 2 graph nodes).
3. `wanted` has length `k < set.copies`. `place_set` checks:
   `let ready = wanted.iter().filter(|node| !replaced(node)).all(|node| copies.iter().any(|c| &c.node_id == node && c.state == "in_sync"));`
4. Because the remaining `k` nodes already hold `in_sync` copies, `ready` evaluates to `true` even though no successor was created for the draining copy.
5. `place_set` deletes the draining copy row and drops its database. The set now has fewer than `copies` copies permanently (health stays yellow, or on a 2-of-3 graph set draining two nodes drops it to 1 copy and stops all graph writes).

**Fix.**

1. Before removing an unwanted copy of a `draining` node (or any unwanted copy that is still `in_sync`), require that `wanted` contains at least `set.copies` non-replaced `in_sync` copies (i.e. a real successor exists and is `in_sync`), not merely that all elements of a shrunk `wanted` list are `in_sync`.
2. Log a clear warning when a `draining` node cannot shed a set because too few zones remain to preserve `set.copies`; an operator who intentionally wants to force the node out anyway uses `remove_node`.

**Trade-offs.** See [D2](#d2-draining-when-fewer-than-copies-zones-remain). A drain with no spare zone stalls cleanly (preserving redundancy and alerting the operator) instead of silently deleting the copy.

---

## H3. Unwanted `joining` rows are never garbage-collected

**Severity:** Medium (lowered from High on revalidation). **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Revalidation note.** In the common case the stray row is temporary. When the old home comes back `lagging`, it reaches `in_sync`, `ready` turns true, and the removal loop deletes the unwanted `joining` copy. The row stays only while a wanted, non-replaced copy is stuck `failed` or `refused`. Until then the cost is wasted catch-up work, with no lost redundancy.

**Where:** `Layout::place_set` and `Layout::probe_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. Node 1 goes `down` past `reallocate_delay`. `place_set` inserts a `joining` copy on replacement node 3.
2. Before node 3 finishes catching up and becoming `in_sync`:
   - Either node 3 is marked `draining` / `removed`, or node 1 comes back `up` (still `lagging`), or a fourth node joins and takes node 3's spot in `wanted`.
3. Node 3 is no longer in `wanted`, and its row is still `state = 'joining'`.
4. `place_set` checks `ready` (every wanted non-replaced node must be `in_sync`). While node 1 is still catching up (or the new replacement is `joining`), `ready` is `false`, so `place_set` returns early at line 1280 without touching node 3's stray `joining` row.
5. Even worse, if `wanted` has a node that is `failed` or cannot reach `in_sync`, `ready` stays `false` indefinitely. Meanwhile `probe_set` sees node 3's copy with `state == "joining"` (neither `"in_sync"` nor `"refused" | "failed"`) and repeatedly schedules catch-up jobs for a copy placement no longer wants (and if node 3 is `removed`, `probe_set` keeps probing/retrying it with backoff).

**Fix.**

1. In `place_set`, unconditionally remove any `copy` whose `state == "joining"` and `!wanted.contains(&copy.node_id)` **before** the `if !ready { return Ok(()); }` gate: a `joining` copy has never been part of an ack quorum and holds no data another copy depends on.
2. Also remove any copy on a `removed` node that is `joining`, `lagging`, or `failed` without waiting for `ready` (keeping only `in_sync` copies gated on `ready`, though a `removed` node is gone anyway).

**Trade-offs.** None. Dropping an unwanted `joining` copy immediately saves build slots, network bandwidth, and disk on the node that no longer needs it.

---

## H4. Joining and replacement copies replay instead of snapshotting, and grace window stacks

**Severity:** High. **When:** Live (any set whose log has not been trimmed past lsn 1, including all graph sets before step 14 and search sets with `REPL_LOG_RETAIN = 1M`). **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Shared fix.** Catch-up snapshots only when a source log row is missing. That is the root cause here and in [graph-copies-review H4](./graph-copies-review.md#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish), and one change to `LaneCopy::catch_up` closes both. The delay to replacement (step 4 below) is a doc fix only.

**Where:** [plan.md step 12](./plan.md#12-step-third-node) ("a `joining` copy is filled by snapshot from an in-sync copy plus catch-up"), [scale.md — replacement and join](../scale.md#replacement-and-join). Code: `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `LaneCopy::catch_up` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A third search node joins, or a replacement is placed after `REPL_REALLOCATE_DELAY_MS`. `place_set` inserts a `joining` row and calls `self.writer.start_catch_up(set_id, node)` (`rebuild: false`).
2. `LaneCopy::catch_up` reads `applied = 0` on the new copy, runs `ensure` + schema, and queries `_repl_log:1..=500` on the source copy.
3. A search set retains up to `REPL_LOG_RETAIN` (1 000 000 entries) / 24 h (and graph sets are not trimmed at all). Unless the source has already trimmed lsn 1, `catch_up` **never snapshots** — it replays up to 1 000 000 historical transactions one by one over WebSocket, rebuilding superseded versions of every doc repeatedly, instead of one `/export` + `/import` of the current state.
4. Separately, for delayed replacement: `replaced(home)` checks `node.state == "down" && node.age >= delay`, where `state_at` is when the monitor moved the node from `suspect` to `down` (`REPL_DOWN_MS` after the last good probe). The actual grace window before replacement starts is `REPL_DOWN_MS + REPL_REALLOCATE_DELAY_MS` (70 s at defaults, not 60 s). And a long pause past that window still triggers full replacements across every shard on the node, which are thrown away as soon as the node resumes.

**Fix.**

1. In `LaneCopy::catch_up`, when `applied == 0` and `to > snapshot_threshold` (e.g., `REPL_CATCHUP_BATCH`, or `0` for `joining` copies when `to > 0`), jump straight to `self.snapshot(...)` and replay only `L0 + 1..=to` (see D3; same root cause as [graph-copies-review H4](./graph-copies-review.md#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish)).
2. Document in [scale.md — replacement and join](../scale.md#replacement-and-join) that `REPL_REALLOCATE_DELAY_MS` runs after the node enters `down` (so total time from last good probe is `REPL_DOWN_MS + REPL_REALLOCATE_DELAY_MS`).

**Trade-offs.** Snapshotting avoids O(history) sequential replays and dramatically cuts join/replacement time on active wikis, while respecting `REPL_MAX_BUILDS_PER_NODE`.

**Decision:** [D3. When a `joining` copy snapshots versus replays](#d3-when-a-joining-copy-snapshots-versus-replays).

---

## M1. `add_joining_copy` and `remove_copy_row` are unfenced in Postgres

**Severity:** Medium. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `store::add_joining_copy`, `store::remove_copy_row`, and `store::set_copy_state` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. Even after fixing C1 so `place_set` checks `writer.is_stopped()`, there is still a TOCTOU window between `is_stopped()` and the SQL execution in Postgres: P1's thread can pause right before calling `add_joining_copy` or `remove_copy_row`, lose its lease to P2, and then resume and execute the SQL.
2. `store::switch_copy_databases` and `store::set_copy_position` already guard their writes with `repl_lease (name, holder, fence, lease_until > now())`, but `add_joining_copy` and `remove_copy_row` execute bare `INSERT` / `DELETE` statements with no lease check.

**Fix.**

1. Pass `(lease, holder, fence)` into `add_joining_copy` and `remove_copy_row` and guard both statements with the same `FOR SHARE OF l` lease check (`l.holder = $holder AND l.fence = $fence AND l.lease_until > now()`) used in `store::switch_copy_databases`.
2. If the fenced statement affects 0 rows because the lease moved, treat it as a fence loss and stop placement.

**Trade-offs.** One `repl_lease` join per copy add/remove (rare membership events only).

---

## M2. Database removal is unfenced and skips the copy build lock

**Severity:** Medium. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `Layout::place_set` and `remove_database` / `built_databases` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `place_set` removes the `repl_copy` row, calls `writer.remove_copy`, and then runs `remove_database` and `built_databases` → `remove_database` directly against the node.
2. Neither call acquires `cluster.copy_build(set_id, node)` nor verifies that the lease is still held at `self.writer.fence()`.
3. Two races:
   - **Cross-process:** If P1 lost its lease between `remove_copy_row` and `remove_database`, P2 may have already re-added a `joining` copy on that node (under the set's base database name) — P1's `REMOVE DATABASE IF EXISTS` deletes P2's newly created database.
   - **In-process:** If a snapshot or `refill_one` was mid-build on that copy when `place_set` removed it, `built_databases` drops the second database out from under the running import.

**Fix.**

1. Hold `cluster.copy_build(set_id, node)` around the database drop for that copy.
2. Only drop databases built under fences `<= self.writer.fence()` (reusing `built_fence`), and verify the lease is still held (via `remove_copy_row` succeeding under the lease fence from M1, plus a `writer.is_stopped()` check before issuing `REMOVE DATABASE`).
3. Bound the dial/drop with `PROBE_DIAL` (or run off the placement loop per H1) so an unreachable node fails fast.

**Trade-offs.** Minimal; reuses `copy_build` and `built_fence` already built for [recover-spec-review H2/M13](./recover-spec-review.md#m13-two-rebuilds-of-one-copy-in-one-process-share-a-second-database).

---

## M3. `remove_copy_row`'s "never the last copy" subquery races under `READ COMMITTED`

**Severity:** Medium. **When:** Latent (requires two concurrent `remove_copy_row` calls on the two copies of one set, e.g. from a stale writer + new writer or operator tooling). **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `store::remove_copy_row` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. `remove_copy_row` runs:
   `DELETE FROM repl_copy WHERE set_id = $1 AND node_id = $2 AND (SELECT count(*) FROM repl_copy WHERE set_id = $1) > 1`.
2. Suppose a set has 2 rows: `(set, node1)` and `(set, node2)`. Two concurrent transactions run `remove_copy_row(set, node1)` and `remove_copy_row(set, node2)` under Postgres's default `READ COMMITTED` isolation.
3. Both evaluate the subquery against snapshots that see `count(*) = 2 > 1`. Each locks and deletes a *different* row, so neither blocks the other.
4. Both commit, leaving the set with **0** `repl_copy` rows, violating the "never remove a set's last copy" invariant.

**Fix.**

1. Wrap `remove_copy_row` in a transaction that first locks the set's `repl_set` row `FOR UPDATE` (or locks all `repl_copy` rows for `set_id` `FOR UPDATE` ordered by `node_id`), checks the lease fence (M1) and `count(*) > 1`, and then deletes the target row.

**Trade-offs.** Serializes concurrent copy removals on the same `set_id`, which is already what should happen.

---

## L1. `remove_copy` drops the lane while catch-up is in flight

**Severity:** Low. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `Writer::remove_copy` and `Mover::finish` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `place_set` removes the `repl_copy` row first, then calls `writer.remove_copy(set_id, node)`, which removes `CopyRt` from `set.copies` and drops its channel sender `tx`.
2. If a catch-up job was already running on that lane, it finishes its current batch (the lane task owns `rx`, not `tx`) and runs `Mover::finish`.
3. `finish` finds no `CopyRt` in `set.copies` (so `revive = false`, harmless), calls `clear_backoff`, and if `reached >= to` calls `retain_scheduled` (harmless, since the removed copy is already gone from `set.copies`).
4. Between `remove_copy_row` and `writer.remove_copy`, a concurrent `retain` still sees the removed copy's `applied` in `set.copies`, which can only hold the trim floor conservatively lower (safe).

**Fix.**

1. Optionally cancel the in-flight catch-up job when `remove_copy` is called (via a per-copy `AtomicBool` cancel flag checked alongside `job.stopped` and `job.down`), so a removed copy stops transferring batches immediately instead of wasting bandwidth until the job ends.

**Trade-offs.** Small; saves wasted work when a copy is removed mid-catch-up.

---

## L2. `drained_nodes` marks an empty `draining` node `removed` on the first tick

**Severity:** Low. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `monitor::tick` in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs); `store::drained_nodes` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. At the top of every monitor tick, `drained_nodes` finds every `repl_node` with `state = 'draining'` and `NOT EXISTS (SELECT 1 FROM repl_copy WHERE node_id = n.node_id)` and immediately flips it to `removed`.
2. If an operator calls `drain_node` on a freshly joined node before any writer's placement has assigned copies to it (or on a node whose pool currently has no sets), it flips straight to `removed` within one probe tick (1 s).
3. This matches the plan ("When the node holds nothing, its state becomes `removed`"), and `removed` is final — worth noting so operators do not use `drain_node` expecting a pause state on an empty node.

**Fix.**

1. None required in code unless a grace period is desired; document in [README.md](./README.md#running-venus-graph-serve) that `drain_node` on an empty node transitions immediately to `removed` on the next monitor tick.

**Trade-offs.** None.

---

## L3. `NodeState::parse` silently maps unknown text to `Down`

**Severity:** Low. **When:** Latent (schema drift or manual DB edit). **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `NodeState::parse` in [place.rs](../../../../crates/surrealastic/src/place.rs).

**Flow.**

1. `NodeState::parse` maps `"up"`, `"suspect"`, `"draining"`, `"removed"`, and `_ => NodeState::Down`.
2. An unexpected state value (e.g., from a future migration run against an older binary) is silently treated as `Down`: kept in rendezvous membership, never placed on for replacements, and never logged.

**Fix.**

1. Match `"down"` explicitly and log a warning (`eprintln!`) on any unrecognized state string before falling back to `NodeState::Down`.

**Trade-offs.** None.

---

## L4. `probe_node` reads one arbitrary database and treats "does not exist" as healthy

**Severity:** Low. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `monitor::probe_node` in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs); `store::node_database` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. `store::node_database` picks `ORDER BY c.set_id LIMIT 1` — whichever copy sorts alphabetically first on that node.
2. In `probe_node`, if querying `_repl:state` on that database returns an error containing `"does not exist"`, `probe_node` treats the probe as **good** (intended for brand-new copies whose database has not been created yet).
3. If the alphabetically first copy on a node is mid-removal, freshly joined without its database, or lost its database on disk while `/health` still returns 200, the monitor only ever checks that one missing database and counts it healthy instead of probing an `in_sync` copy on that node.

**Fix.**

1. Prefer an `in_sync` copy in `store::node_database` (`ORDER BY (c.state <> 'in_sync'), c.set_id LIMIT 1`) so the monitor probes a live database whenever one exists on the node.

**Trade-offs.** One extra sort key on a tiny per-node set of rows; better probe signal during joins and removals.

---

## L5. `place_set` recomputes `ranking` twice per set per pass

**Severity:** Low. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `homes` and `ranking` in [place.rs](../../../../crates/surrealastic/src/place.rs).

**Flow.**

1. `place_set` calls `place::homes(set_id, copies, &members)` (which calls `ranking(set_id, &members)` — hashing every member with xxh3, allocating, and sorting).
2. Then for every `replaced(home)` in `homes`, `place_set` calls `place::ranking(set_id, &members)` **again** inside the loop, re-hashing and re-sorting the entire member list once per replaced home.
3. Cheap for 3 nodes, unnecessary allocation and hashing on the post-notice loop with larger clusters.

**Fix.**

1. Compute `let ranked = crate::place::ranking(set_id, &members);` once per set in `place_set`, derive `homes` from `ranked` (or add a `homes_from_ranking` helper), and walk the same `ranked` slice for replacements.

**Trade-offs.** Cleaner code and zero duplicate hashing/sorting.

---

## L6. Test coverage gaps in `third_node` and `compose`

**Severity:** Low. **When:** Live. **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** [plan.md Exit 1 and step 12](./plan.md#12-step-third-node). Code: [third_node.rs](../../../../crates/venus-graph/tests/third_node.rs), [compose.rs](../../../../crates/venus-graph/tests/compose.rs).

**Flow.**

1. `compose.rs` checks only three SurrealDB services (`surreal-graph`, `surreal-search-0`, `surreal-search-1`); `surreal-search-2` (`:28733`) and `surreal-search-2-init` are not asserted for loopback publish, own volume, 1 GB cap, 64 MB cache, user 65532, or profile isolation.
2. `third_node.rs` does not test:
   - A stale/stopped writer's placement not adding or removing copies after lease loss (C1, M1).
   - A `joining` copy on a node that drops out of `wanted` before reaching `in_sync` being garbage-collected (H3).
   - Draining when fewer than `copies` zones remain (H2).
3. `no_id_reuse` calls `wipe_search` by hand before `join_node` to simulate a new disk. It does not prove what happens if an operator re-joins a machine without wiping stale databases first (or that stale databases from the old `node_id` do not interfere).

**Fix.**

1. Extend `compose.rs` to check `surreal-search-2` alongside the other graph-profile services.
2. Add focused tests (in `layout_live` or `third_node`) for C1 (stopped writer placement is a no-op), H3 (aborted `joining` copy is removed), and H2 (drain below `copies` zones).

**Trade-offs.** Minor test runtime increase; directly pins the high-severity fixes above.

---

## L7. `reallocate_delay` can start late when `LISTEN repl_map` is blocked

**Severity:** Low. **When:** Latent (requires Postgres `LISTEN` connection down or blocked while `REPL_MAP_RELOAD_MS` is at its 30 s default). **Status:** Open. [Back to summary](#third-node-and-placement-review)

**Where:** `Layout::open` (`place` task) and `Inner::apply_nodes` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `run_map_watch` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs).

**Flow.**

1. The `place` task only runs on the probe timer when `down_since` is non-empty (`if timed && !anyone_down { continue; }`).
2. `down_since` is populated only by `apply_nodes` when `run_map_watch` publishes a `NodeSnap` (on `NOTIFY repl_map` or every `REPL_MAP_RELOAD_MS`, 30 s).
3. If the `LISTEN` connection drops right before a node goes `down`, `down_since` stays empty until the listener reconnects or the 30 s reload fires. Once it does, `age` is read from Postgres's `state_at` (so the delay itself is not restarted), meaning the worst-case delay in noticing `down` is bounded by `min(reconnect_backoff, REPL_MAP_RELOAD_MS)`.

**Fix.**

1. None strictly needed — `state_at` ensures the timer does not reset, and reconnect backoff starts at 250 ms. Documenting that `REPL_MAP_RELOAD_MS` bounds fallback detection when `LISTEN` is unavailable is enough.

**Trade-offs.** Polling `repl_node` every probe tick when no node is down would waste Postgres queries to save a rare reconnect race.

---

## Doc updates

Alongside the fixes above, three documentation lines need alignment:

- [plan.md step 12](./plan.md#12-step-third-node) and [scale.md — replacement and join](../scale.md#replacement-and-join): align "filled by snapshot from an in-sync copy plus catch-up" with [H4](#h4-joining-and-replacement-copies-replay-instead-of-snapshotting-and-grace-window-stacks), and note that `REPL_REALLOCATE_DELAY_MS` starts after the node enters `down` (total `REPL_DOWN_MS + REPL_REALLOCATE_DELAY_MS`).
- [README.md — running `venus-graph serve`](./README.md#running-venus-graph-serve): note that `drain_node` on an empty node transitions immediately to `removed` on the next monitor tick ([L2](#l2-drained_nodes-marks-an-empty-draining-node-removed-on-the-first-tick)), and reflect the lease-fenced placement behavior once [C1](#c1-placement-and-probe-act-on-a-dead-writer) is fixed.
- [plan.md step 12](./plan.md#12-step-third-node): link to this review (`third-node-issues.md`) once fixes are tracked.

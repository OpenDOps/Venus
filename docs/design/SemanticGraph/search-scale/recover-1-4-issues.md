# Recover steps 1–4 review

This review covers the code that [recover.md](./recover.md) steps 1–4 added: catch-up, snapshot, occupied lsn, and hole (2026-11-12). Most of it is in [writer.rs](../../../../crates/surrealastic/src/writer.rs), with smaller parts in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs), [layout.rs](../../../../crates/surrealastic/src/layout.rs), and [http.rs](../../../../crates/surrealastic/src/http.rs). All step 1–4 scenarios pass. The issues below are logic gaps those scenarios do not reach, and performance costs on the write, catch-up, and probe paths.

Code is referenced by function name, because line numbers move.

| # | Severity | Issue | Kind | Status |
| --- | --- | --- | --- | --- |
| [H1](#h1-a-wiped-copy-replayed-from-1-gets-no-owner-schema) | High | A wiped copy replayed from 1 gets no owner schema | Correctness | Done |
| [H2](#h2-a-set-whose-copies-all-answer-gap-stays-dead) | High | A set whose copies all answer `gap` stays dead | Correctness | Done |
| [H3](#h3-commit_hole-can-wait-forever-holding-the-failed-caller) | High | `commit_hole` can wait forever, holding the failed caller | Correctness | Done |
| [M1](#m1-finish-overrides-refused) | Medium | `finish` overrides `refused` | Correctness | Done |
| [M2](#m2-a-refused-or-failed-copy-can-be-a-catch-up-or-snapshot-source) | Medium | A `refused` or `failed` copy can be a catch-up or snapshot source | Correctness | Done |
| [M3](#m3-replies-are-classified-by-error-text) | Medium | Replies are classified by error text | Correctness | Done |
| [M4](#m4-the-catch-up-read-log-grows-without-bound) | Medium | The catch-up read log grows without bound | Memory | Done |
| [M5](#m5-a-waiting-shard-write-holds-the-layouts-apply-lock) | Medium | A waiting shard write holds the layout's `apply` lock | Blocking | Done |
| [M6](#m6-the-probe-loop-is-serial) | Medium | The probe loop is serial | Latency | Done |
| [M7](#m7-settle_short-waits-before-its-first-resend-and-resends-one-copy-at-a-time) | Medium | `settle_short` waits before its first resend and resends one copy at a time | Latency | Done |
| [M8](#m8-every-send-clones-the-whole-entry-twice) | Medium | Every send clones the whole entry twice | CPU / memory | Done |
| [M9](#m9-six-lock-acquisitions-per-send) | Medium | Six lock acquisitions per send | CPU | Done |
| [M10](#m10-a-snapshot-holds-the-whole-dump-in-memory) | Medium | A snapshot holds the whole dump in memory | Memory | Done |
| [L1](#l1-write-can-fail-instead-of-waiting-at-the-occupied-gate) | Low | `write` can fail instead of waiting at the occupied gate | Correctness | Done |
| [L2](#l2-an-lsn-stays-unsettled-after-lane-closed) | Low | An lsn stays unsettled after `lane closed` | Correctness | Done |
| [L3](#l3-settle_short-gives-up-without-rolling-the-head-back) | Low | `settle_short` gives up without rolling the head back | Correctness | Done |
| [L4](#l4-three-loops-poll-every-20-ms) | Low | Three loops poll every 20 ms | Latency / CPU | Done |
| [L5](#l5-a-resend-queued-behind-the-catch-up-it-just-started) | Low | A resend queued behind the catch-up it just started | Wasted work | Done |
| [L6](#l6-a-postgres-write-on-every-catch-up-start) | Low | A Postgres write on every catch-up start | Wasted work | Done |
| [L7](#l7-unsettle-spawns-from-drop) | Low | `Unsettle` spawns from `Drop` | Robustness | Done |
| [L8](#l8-the-snapshot-decision-uses-a-stale-source-position) | Low | The snapshot decision uses a stale source position | Correctness | Done |
| [L9](#l9-one-task-per-target-copy-per-write) | Low | One task per target copy per write | CPU | Done |

## Fix order

1. **H1** and **M1**: small, and both put wrong data or a wrong state into the cluster.
2. **H3**, **M7**, then **L1**, **L2**, and **L5**: the hole and the resend loop become background tasks that send to all copies at once. This also removes most of the added latency.
3. **H2** with **L3**: rederive the head from the copies in-process.
4. **M3**: classify replies by error type in `link.rs`.
5. **M2** and **L8**: choose the source correctly.
6. **M5** and **M6**: take blocking work out of the layout's locks and the probe loop.
7. **M8**, **M9**, **L4**, **L6**, and **L9**: hot-path cost. Measure before and after with the 200-write burst in `one_in_flight`.
8. **M4** and **M10**: memory. M10 matters before [step 14](./plan.md#14-step-backup) exports a real graph.

---

## H1. A wiped copy replayed from 1 gets no owner schema

**Severity:** High. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `LaneCopy::catch_up` in `writer.rs`.

**Example.** A Venus shard copy on :28732 loses its database while the shard's log still starts at 1. The next live write gets `gap at 0`, and catch-up replays entries 1..head onto the copy.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as Writer (lane of :28732)
    participant B as :28732 shard copy
    participant A as :28731 shard copy
    W->>B: state_of → applied 0
    W->>B: link::ensure (only _repl, _repl_log)
    W->>A: SELECT * FROM _repl_log:1..=500
    W->>B: replay entries 1..N
    Note over B: UPSERT heading:… creates a SCHEMALESS table, with no heading_text index
    Note over B: copy is in_sync and a router reads it: @@ on heading fails
```

`link::ensure` creates only the replication tables. The owner's `schema(set)` statements (the search tables, the BM25 indexes, and the layout's `_layout`, `_layout_rids`, `_layout_item`) are applied only by `Layout::open` through `ensure_one`. The replayed `UPSERT`s then create schemaless tables. The copy reports `in_sync` and has the right rows, but every `@@` read on it fails, because the `SEARCH` index does not exist. The step 1 test "Wiped log kept" passes because a plain set has no owner schema. A snapshot is not affected, because the export carries the schema.

**Fix.** Give the writer the schema the layout applies.

1. `Layout::open` calls `writer.set_owner(owner)`. The field already exists and is never set.
2. Move the layout DDL (`ITEM_DDL` for a commit set, `CURSOR_DDL` for a shard) behind one function, `schema_for(set) -> Vec<String>`, that both `ensure_one` and the writer use.
3. In `LaneCopy::catch_up`, when `applied == 0`, run `ensure`, then that schema, then replay. The lane needs the statements, so `Mover::start` puts them in the `CatchUp` job.
4. Extend "Wiped log kept" to a layout shard: after replay from 1, `INFO FOR TABLE heading` on :28732 shows `heading_text`, and a word search through that copy returns the doc.

**Actual:** `schema_for` / `join_schema` in `layout.rs`. `Layout::open` calls `writer.set_owner` and `writer.set_schema`. `Mover::start` copies those statements onto the catch-up job. `LaneCopy::catch_up` at `applied == 0` runs `ensure`, then that schema, then replay. Tests: `schema_for_commit_vs_shard`; `wiped_log_kept_on_a_layout_shard` in `layout_live`.

---

## H2. A set whose copies all answer `gap` stays dead

**Severity:** High. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Writer::write` (the nobody-committed branch and the `mark_lagging(...)?` calls), `Mover::settle_short` (the give-up branch).

**Example.** `ack` 2, copies A and B, head 10.

1. Write W11 is sent. A times out and B times out. Each may or may not have committed 11.
2. Before those replies arrive, W12 is issued and queued behind W11.
3. Nobody answered `ok`, and the misses are transport errors, not rejections, so W11 does not write a hole (step 4 rightly limits holes to rejections). 11 is no longer the tip, so the head does not roll back. W11 returns an error.
4. W12 gets `gap at 10` from both copies. While W11 was unsettled it waited; now it gives up with "behind a gap no earlier write fills".
5. Every later write gets `lsn` 13, 14, … and `gap at 10` on every copy, and fails the same way.

The same dead state follows a Postgres error in `mark_lagging(...)?` inside `write`: the `?` returns after the `lsn` was issued, without rolling back the head or settling it.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as Writer (head 10)
    participant A
    participant B
    W->>A: 11 (prev 10)
    W->>B: 11 (prev 10)
    W->>A: 12 (prev 11), queued
    W->>B: 12 (prev 11), queued
    A--xW: 11 timed out
    B--xW: 11 timed out
    Note over W: nobody committed, not tip: no rollback, no hole
    A-->>W: 12 → gap at 10
    B-->>W: 12 → gap at 10
    Note over W: head 12, both copies at 10. Every later write: gap
```

Only a new `Writer` (a restart or a takeover) recovers, because `load_set` rederives the head from the copies.

**Fix.** Recover in-process, using the rule `load_set` already applies.

1. Add `Mover::rederive_head(set)`: read `_repl:state` from every reachable copy and set the head to the highest `(applied_lsn, applied_fence)`.
2. Call it when every copy answered `gap` and nothing is unsettled below. That covers `settle_short`'s give-up branch and the nobody-committed branch when the lsn is not the tip.
3. If a copy is above the others (it committed 11 after its timeout), the head becomes 11, and the others are caught up from it. That entry is history and stays.
4. Replace the `?` on `mark_lagging` with logging: a failed Postgres state write must not abandon an issued lsn.
5. Test: `DropConnection` on both copies while two writes overlap, then clear the fault. The set accepts the next write, and both copies have a contiguous log.

**Actual:** `Mover::rederive_head` reads `_repl:state` from reachable copies and sets the head to max `(applied_lsn, applied_fence)`. Copies at that head go `in_sync`; copies behind it get a catch-up. Called from `Writer::write` when nobody committed and the lsn is not the tip, and from `settle_short` on give-up. `mark_lagging` errors are logged, not returned. Test: `overlapping_drop_connection_does_not_kill_the_set` (`DropConnectionSlowOnce` so the writes overlap).

---

## H3. `commit_hole` can wait forever, holding the failed caller

**Severity:** High. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::commit_hole`, called from `Writer::write`.

**Example.** `ack` 2, copies A and B. B is `refused` from an earlier entry. Entry 4's body is rejected by A, the only copy it was sent to, and 5 is already issued. The writer must write a hole at 4 on `ack` (2) copies, but only A can take it. The hole loop never reaches 2. The caller of entry 4 never gets its error, and entry 5's caller waits behind it.

The same happens when a copy is unreachable. It also wastes time: each round sends the hole to every copy, then awaits their replies one at a time, so a dead copy costs an 8 s lane timeout every round.

**Data flow.**

```mermaid
sequenceDiagram
    participant C as Caller of entry 4
    participant W as write (lsn 4)
    participant A
    C->>W: write
    W->>A: 4
    A-->>W: rejected
    Note over W: every copy rejected, 5 already issued → commit_hole
    loop until 2 copies hold the hole
        W->>A: hole at 4
        A-->>W: ok (1 of 2)
        Note over W: B is refused: never 2
    end
    Note over C: never returns
```

**Fix.**

1. The hole has to land before 5 can, but the caller of 4 does not need to wait for it. Queue the hole, then return the rejection to the caller at once.
2. A background task owns landing the hole, as `settle_short` does for a short entry. It sends to all copies concurrently and resends each probe interval.
3. When the copies left cannot reach `ack` (B is `refused`), the hole waits for the repair, as an occupied lsn does ([step 7](./recover.md#7-divergence)). Successor 5 is short behind it, which is correct.
4. Test: `ack` 2 with B refused, then two overlapping writes whose older body A rejects. The older call returns its error within 1 s.

**Actual:** `queue_hole` inserts the lsn into `occupied`, spawns `land_hole`, and returns. `land_hole` sends to all eligible copies at once and resends each probe interval until `ack` copies hold it; a refused copy leaves it waiting for repair. The failed write returns its rejection immediately. `Unsettle` moves to the hole task so successors stay short. Test: `hole_caller_returns_while_a_copy_is_refused`.

---

## M1. `finish` overrides `refused`

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::finish`, `Mover::mark_refused`.

**Example.** :28732 is `lagging`, and its catch-up job is running on its lane. A late reply for an earlier entry arrives in `settle_late`: :28732 rejected a body that :28731 committed. `mark_refused` sets the copy to `refused` and `catching = false`. A moment later the catch-up job finishes, and `finish` sets the copy to `in_sync` without checking. The refused copy is back in the live stream and readable, with data that does not match its log.

**Data flow.** `settle_late` → `mark_refused` (state `refused`, `catching` false) → the lane's catch-up job returns → `finish(Ok)` → state `in_sync`, `repl_copy` `in_sync`.

**Fix.** In `finish`, leave a `refused` or `failed` copy as it is: only set `catching = false`. The same guard belongs in `mark_in_sync`, which today only skips catching copies.

**Actual:** `finish` (Ok and Err) and `mark_in_sync` leave `refused`/`failed` in place and do not write `in_sync` to Postgres. Tests: `finish_does_not_revive_a_refused_copy` (late refusal while catch-up is queued); `catch_up_skips_a_refused_copy`.

---

## M2. A `refused` or `failed` copy can be a catch-up or snapshot source

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::start`, where the source is chosen.

**Example.** `ack` 1, copies A and B. A is `refused`; its data does not match its log. B is wiped and starts a catch-up. The source is the copy with the highest `(state == in_sync, applied)` among the copies that are not catching. No copy is in sync, so A wins on `applied`, and B is replayed or snapshotted from A's untrustworthy rows.

**Data flow.** `on_gap` or the probe → `Mover::start` → `max_by_key((in_sync, applied))` over non-catching copies, including `refused` → `CatchUp { source: A }` → B's lane reads A's log or exports A.

**Fix.** Exclude `refused` and `failed` copies from the source candidates. With no candidate left, the job fails with "no other copy to catch up from", and B waits for a repair or a refill.

**Actual:** `Mover::start` drops `refused` and `failed` copies from the source `max_by_key`. `CatchUp` with no source still runs (the target may already be at the head) and then fails with "no other copy to catch up from". Tests: `catch_up_does_not_read_a_refused_source`; `snapshot_does_not_use_a_refused_source`.

---

## M3. Replies are classified by error text

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `transport`, `resource`, and `classify` in `writer.rs`.

**Example.** A body is rejected by a schema assertion whose message is `Found NONE for field closed_at, but expected a datetime`. The message contains `closed`, which `transport` reads as a transport error. Instead of `refused`, the copy becomes `lagging`, and catch-up replays the same failing entry each probe interval with backoff: the loop step 3 removed for refusals. The reverse also happens: a transport failure whose message has none of the needles becomes a refusal, and a healthy copy is marked `refused`.

**Data flow.** `link::apply` returns `anyhow::Error` (a `surrealdb::Error` flattened to text) → `classify` searches the cause chain's text for `connection`, `closed`, `reset`, `refused`, … → `Resend` or `Refused`.

**Fix.** Classify where the type is still known. In `link::apply`, map the `surrealdb::Error` variant (connection or WebSocket error, versus a query or database error) and a timeout to an enum `SendError { Transport, Resource, Body }`. The lane returns that enum, and `classify` matches on it. Resource errors remain a text match on the database error, but only for that variant. Test: a body that fails an assertion on a field named `closed_at` makes the copy `refused`, not `lagging`.

**Actual:** `link::apply` and the lane return `SendError`. `classify` matches the enum. WS/HTTP/connection variants (and lane timeouts) are `Transport`; query/database errors are `Body`, except resource needles on that variant only. Tests: `closed_at_assertion_is_body_not_transport`; `closed_at_assertion_is_refused_not_lagging`.

---

## M4. The catch-up read log grows without bound

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::reads`, pushed in `LaneCopy::catch_up`.

**Example.** A `serve` process runs for a week. Every catch-up range read pushes a `(String set_id, from, to)`, and nothing removes them. Only the `fault` hook `catch_up_reads` reads the vector, but it is filled in every build. Memory grows with every catch-up.

**Fix.** Compile the vector and its push only with `#[cfg(feature = "fault")]`, which `rejected_replays` already does. If production wants a metric, use a counter.

**Actual:** `Mover::reads` and the range push are `#[cfg(feature = "fault")]` only. Under `fault`, each catch-up job replaces that set's previous ranges, so `catch_up_reads` is the last job and the log cannot grow. Tests: `catch_up`; `batch`; `catch_up_read_log_does_not_grow`.

---

## M5. A waiting shard write holds the layout's `apply` lock

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Inner::apply_group`, `Inner::fan_out`, and `Inner::apply_queued` in `layout.rs`.

**Example.** Shard 1's write is short behind a hole (step 4). It is correct for that write to wait. But `fan_out` and `apply_queued` hold the layout's `apply` mutex for the whole time, so the pump cannot apply a queued commit to shard 0. Another `Layout::write` waits at `apply` as well. With `ack` 2 on the commit set and a refused copy, a commit-set write waits for [step 7](./recover.md#7-divergence)'s repair while holding nothing, but the next `Layout::write` still serializes behind it.

**Data flow.** `Layout::write` → `apply.lock()` → `fan_out` → per shard `apply_in_order` → `apply_group` → `writer.write(shard set)` → short → `settle_short` waits for the hole → `apply` stays held → the pump's `apply_queued` blocks on `apply` for every shard.

**Fix.** The lock exists to order one shard's queue against live writes, which issue 1 of [steps-1-9-issues.md](./steps-1-9-issues.md) required. Make it per shard: one `Mutex<()>` per shard index instead of one per layout. A waiting shard then blocks only its own queue.

**Actual:** One `Mutex<()>` per shard index (`Inner::shard_apply`). `apply_in_order` takes that shard's lock and queues a failed commit before releasing it. `apply_queued` `try_lock`s so a waiting shard does not stall the pump. `Layout::write` no longer holds a layout-wide apply lock; `define_on` takes only the named shard's lock. Tests: `apply_lock_blocks` (same shard serializes, 0 vs 1 do not); `waiting_shard_does_not_block_other_shards`; `queue_order_under_revive`.

---

## M6. The probe loop is serial

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Inner::probe_all` and `Inner::probe_set` in `layout.rs`.

**Example.** One wiki with a commit set and two shards on :28731 and :28732. :28732 is down. Each tick:

- `node_ready(:28732)` runs once per set that has a copy there, three times, and each one waits the full 400 ms connect timeout. That is 1.2 s per tick spent on one dead node.
- For a copy that answers but is `lagging`, the probe awaits `catch_up_copy` for up to 8 s before it looks at the next set.

With the default `REPL_PROBE_MS` of 1 s, one dead node or one long catch-up delays every other set's probe by seconds.

**Data flow.** Probe timer → `probe_all` → for each set, sequentially, `probe_set` → for each copy, sequentially, `node_ready` (blocking TCP in `spawn_blocking`) → `catch_up_copy` awaited with an 8 s timeout.

**Fix.**

1. Probe each node once per tick, all nodes concurrently, and store the result in `probes`.
2. `probe_set` reads `probes` and does no network work itself.
3. Do not await catch-up in the probe. `Mover::start` already queues a lane job. The probe starts it and moves on; the next tick sees `catching`. Record the backoff from the job's result in `finish`.

**Actual:** `probe_all` TCP-probes unique nodes concurrently (`probe_urls`) then `probe_set` reads `probes` and `start_catch_up` without waiting. A copy with no non-catching source is left for the next tick. `Mover::finish` clears or records backoff. Explicit `Layout::catch_up` still waits. Tests: `probe_set_does_no_network`; `probe_all_probes_nodes_once`; `probe_each_node_once_per_tick`; `probe_does_not_wait_for_catch_up`; `catch_up_failure_backs_off`; `recovery_backoff_doubles_and_caps`.

---

## M7. `settle_short` waits before its first resend and resends one copy at a time

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::settle_short`.

**Example.** `ack` 2. :28732's reply to entry 7 is lost (step 3's "Occupied lsn"). Its resend would answer `already` in a few milliseconds. `settle_short` first sleeps a full probe interval (1 s by default), so the caller waits at least 1 s for a write that was already safe. With several pending copies, each resend awaits its reply before the next is sent, so one dead copy (an 8 s lane timeout) delays the others.

**Data flow.** `write` → short → spawned `settle_short` → `sleep(probe)` → for each pending copy, sequentially: queue the entry, await the reply → next round.

**Fix.** Send the first resend round at once and wait between rounds only. Queue the resend to all pending copies, then await the replies together (`FuturesUnordered`). Use a shorter first retry (for example 50 ms, doubling up to the probe interval) rather than the probe interval itself.

**Actual:** First round is sent immediately; later rounds sleep 50 ms, doubling up to `probe`. Pending copies are queued onto a `JoinSet` and replies are awaited together; `ack` can return without waiting for the rest. Tests: `occupied_lsn_resend_already` (2 s probe, write returns in under 1 s); `occupied_lsn_holds_the_set`; `resource_error_is_resent`; `settle_short_resends_pending_together`; `resend_wait_doubles_up_to_probe`.

---

## M8. Every send clones the whole entry twice

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Writer::write` (`entry.clone()` per target lane), `LaneCopy::send` (`entry.clone()` for the spawned apply), and the same in `settle_short` and `commit_hole`.

**Example.** A 256-item shard pack is several hundred KB of statements and parameters. With two copies, one write clones it twice into the lane jobs and twice more into the spawned apply tasks: four deep copies of the body per write. Catch-up's replay adds another per entry.

**Fix.** Carry `Arc<Entry>` in `Job::Entry` and into the apply task. The body is never mutated after the `lsn` is issued.

**Actual:** `Job::Entry` holds `Arc<Entry>`. `write` wraps the issued entry once and `Arc::clone`s it onto each lane; `LaneCopy::send` clones the Arc into the apply task. `settle_short`, `land_hole`, and catch-up replay share the same way. Tests: `send_shares_the_entry`; recover write/resend/hole/catch-up; `one_in_flight`; `one_in_flight_with_catch_up`.

---

## M9. Six lock acquisitions per send

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `LaneCopy::send`, `enter`, `leave`, `Cluster::count_send`, and `Cluster::take_fault`.

**Example.** One entry to one copy takes `inflight` and `peak` (tokio mutexes) in `enter`, `inflight` again in `leave`, and `copy_sends` and `faults` (std mutexes) in the cluster. It also allocates a `String` key three times. The fault and send-count hooks run in production builds, where nothing ever sets a fault.

**Fix.**

1. Give each lane its own `AtomicU32` in-flight counter and `AtomicU32` peak. The lane is the only sender to its copy, so no map or lock is needed.
2. Compile `count_send` and `take_fault` only with `#[cfg(feature = "fault")]`.
3. The global `sends` counter is already atomic; keep it.

**Actual:** Each lane holds `Arc<AtomicU32>` inflight and peak; `enter`/`leave` are fetch_add/fetch_max/fetch_sub. `count_send`, `take_fault`, and their maps compile only with `fault`. Tests: `enter_tracks_peak_without_a_map`; `send_does_not_lock_per_copy`; `one_in_flight`; `one_in_flight_with_catch_up`; recover `sends_to` / fault paths.

---

## M10. A snapshot holds the whole dump in memory

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `http::export` and `http::import`.

**Example.** A graph set of 2 GB is snapshotted into a new copy. `export` reads the whole response into a `String` (2 GB). `import` sends it as one request body. With `REPL_MAX_BUILDS_PER_NODE` = 2, two builds into a node hold 4 GB in a writer process. At fixture scale this does not show. It matters for step 12's replacement copies and step 14's nightly export of a real wiki.

**Fix.** Stream it. `export` writes the response body to a temporary file as it arrives. `import` sends from that file with `Content-Length` set to the file size, then deletes it. Memory per build drops to the copy buffer.

**Actual:** `export` returns `Dump` (a temp file). Headers are read up to `\r\n\r\n`; the body is `io::copy`'d to the file. `import` sends that file with `Content-Length` and `Drop` deletes it. Tests: `export_streams_to_a_file_and_import_streams_it_back`; `export_http_error_deletes_the_file`; `dump_file_is_removed_on_drop`; `header_end_can_span_a_chunk_boundary`; `snapshot_streams_the_dump`; recover `wiped_trimmed`, `fuzzy_export`, `build_cap`.

---

## L1. `write` can fail instead of waiting at the occupied gate

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Writer::write`, the gate and the issue block.

**Example.** Write W2 polls the gate, finds it free, and releases the lock. Before W2 re-locks to issue its lsn, write W1 goes short and adds its lsn to `occupied`. W2 re-locks, sees `occupied` is not empty, and returns "set has an unsettled lsn". It should have waited at the gate.

**Fix.** Check the gate and issue the lsn under one lock acquisition, and loop back to the gate when it is busy.

**Actual:** The occupied check and the lsn issue share one `sets` lock; a busy gate sleeps and retries. Tests: `occupied_gate_waiters_do_not_fail`; `occupied_lsn_holds_the_set`; `write_gate_and_unsettle_cover_l1_l2`.

---

## L2. An lsn stays unsettled after `lane closed`

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Writer::write`, the issue block.

**Example.** `set.unsettled.insert(lsn)` runs, then `lane.send(...).context("lane closed")?` fails (the lane task ended). The `?` returns before the `Unsettle` guard exists, so that lsn stays in `unsettled` forever. Every later write whose copies answer `gap` then waits for it ([step 4](./recover.md#4-hole)), and `on_gap` never starts a catch-up for that set again.

**Fix.** Create the `Unsettle` guard right after `insert`, before any lane send, and roll the head back on that error.

**Actual:** `Unsettle` is created immediately after `unsettled.insert`. A failed `lane.send` rolls `head` back to `prev` and drops the guard (lock released first). Tests: `lane_closed_rolls_back_and_clears_unsettled`; `write_gate_and_unsettle_cover_l1_l2`.

---

## L3. `settle_short` gives up without rolling the head back

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::settle_short`, the "behind a gap no earlier write fills" branch.

**Example.** The branch clears `occupied` and returns an error, but leaves `head` at this lsn, even when it is the tip. The next write then issues lsn + 1, and every copy answers `gap` again.

**Fix.** Part of [H2](#h2-a-set-whose-copies-all-answer-gap-stays-dead): rederive the head from the copies instead of keeping it.

---

## L4. Three loops poll every 20 ms

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** the occupied gate in `Writer::write`, `Cluster::snapshot_hold_point`, and the source wait in `LaneCopy::catch_up`.

**Example.** Ten callers waiting at the occupied gate for a refused copy's repair wake up 500 times a second between them and take the `sets` lock each time. Catch-up waiting for an in-flight entry on its source re-reads the source's log every 20 ms for up to 8 s.

**Fix.** Use `tokio::sync::Notify`: `settle` notifies the gate's waiters, and a lane notifies after each applied entry, which the source wait listens for. The test hook can stay a poll.

**Actual:** Occupied-gate waiters subscribe to `Notify` before taking the `sets` lock, then await when `occupied` is set; `settle` (and the all-rejected rollback) call `notify_waiters`. Each lane `leave_send` notifies after a send. Catch-up's source wait subscribes to that notify, then `select!`s it against the remaining `SOURCE_WAIT`. `snapshot_hold_point` still polls every 20 ms. Tests: `occupied_gate_and_source_wait_use_notify`; recover `occupied_gate_waiters_sleep_on_notify` (five waiters over 1 s stay well below a 20 ms poll).

---

## L5. A resend queued behind the catch-up it just started

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::settle_short`, the `Reply::Resend` arm for a `gap`.

**Example.** A pending copy answers `gap`. `settle_short` starts its catch-up, which queues a job on its lane, then keeps the copy in `still`. The next round queues the same entry behind that catch-up, which applies it first, so the resend answers `already`. Each round costs a round trip that does nothing.

**Fix.** After starting a catch-up for a copy, do not resend to it. Let `holding()` pick it up once `finish` reports the copy at or past the lsn.

**Actual:** `settle_short` keeps a `catching` list. A gap that `start`s catch-up goes there, not `still`. Copies that already have a job on the lane (`on_gap` from the live send) are skipped too. When some copy committed, empty `pending` with `catching` nonempty waits for `holding()`. When nobody committed, catch-up cannot invent the row: the all-gap branch still rederives (H2). Tests: `settle_short_does_not_resend_behind_catch_up` (source); recover `settle_short_does_not_resend_behind_catch_up` (`ack` 2, wipe B, write 4: 0 short resends, 1 gap send + 4 catch-up applies).

---

## L6. A Postgres write on every catch-up start

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Mover::start`.

**Example.** `start` always calls `set_copy_state(.., "lagging")`. The copy is usually already `lagging` (the probe started it), so the statement updates nothing, but it is still a Postgres round trip, and on a `gap` trigger it sits on the path a write takes.

**Fix.** Write the state only when the in-memory state changed from `in_sync` to `lagging`, the same rule as everywhere else ("`repl_copy` is written only when a copy changes state").

**Actual:** `start` records whether the copy was `in_sync`, sets `lagging` in memory only then, and calls `set_copy_state` only in that case. Already `lagging` (probe, `force_lagging`) queues the job with no Postgres write. Tests: `catch_up_start_writes_state_only_when_it_changes` (source); recover `catch_up_start_writes_state_only_when_it_changes` (already `lagging`: 1 `set_copy_state` from `finish`; `in_sync` gap: 2, start then `finish`).

---

## L7. `Unsettle` spawns from `Drop`

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `impl Drop for Unsettle`.

**Example.** When the `sets` lock is busy, `drop` calls `tokio::spawn`. If a `Writer` future is ever dropped outside a Tokio runtime (in a synchronous test teardown, for example), `tokio::spawn` panics inside `Drop`.

**Fix.** Use `tokio::runtime::Handle::try_current()` and spawn only when it succeeds. Otherwise leave the entry: the set goes away with the writer.

**Actual:** Busy-lock Drop uses `Handle::try_current()`; spawn only on `Ok`. No runtime: return and leave the lsn. Tests: `unsettle_drop_uses_try_current`; `unsettle_drop_clears_when_lock_is_free`; `unsettle_drop_outside_runtime_does_not_panic`; `unsettle_drop_spawns_when_lock_is_busy`.

---

## L8. The snapshot decision uses a stale source position

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `LaneCopy::catch_up`.

**Example.** The job is created with `source_applied` = 40, from the writer's memory. The target needs entry 41. The source has since applied 41, but its log row for 41 has been trimmed ([step 9](./recover.md#9-retention)). The read returns nothing. Because `from` (41) > `source_applied` (40), the job treats 41 as in flight, waits 8 s, and fails instead of snapshotting at once.

**Fix.** When a read returns nothing, read the source's `_repl:state` (one row) and use that for the decision: if the source has applied `from`, snapshot; otherwise wait.

**Actual:** An empty `_repl_log` read calls `state_of` on the source. `from <= source_now` snapshots; otherwise the source wait runs. The job's `source_applied` is not used for that branch. Tests: `catch_up_empty_read_uses_live_source_state`; recover `catch_up_snapshots_when_source_applied_is_stale` (trim the needed row, stale memory below it: snapshot in under `SOURCE_WAIT`, not an 8 s miss).

---

## L9. One task per target copy per write

**Severity:** Low. **Status:** Done. [Back to summary](#recover-steps-14-review)

**Where:** `Writer::write`, the reply collection.

**Example.** Each write spawns one task per target copy only to forward a `oneshot` reply into an `mpsc` channel. A 200-write burst on a two-copy set spawns 400 tasks that each do one hand-off.

**Fix.** Collect the replies with `FuturesUnordered` over the `oneshot` receivers. When the ack is met and replies are still outstanding, move the `FuturesUnordered` into `settle_late` instead of the channel.

**Actual:** `write` pushes each `oneshot` into a `FuturesUnordered` and polls it in the write task. After ack, that set moves into `settle_late`, which drains it on one task. Tests: `write_replies_are_not_a_task_per_copy`; live `burst_does_not_spawn_a_task_per_copy` (200 writes × 2 copies: alive tasks grew by 203, the 200 writers plus a few, not those writers plus 400 hand-off tasks).

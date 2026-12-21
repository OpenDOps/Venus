# Recover

Subplan of [step 10](./plan.md#10-step-recover). Nine steps, in order. A step starts when its `dependsOn` step is done. The accept rules are the scenarios under that step. Encode those scenarios as tests where the How line names a command. Do not add scenarios.

The writer is the only process that moves log entries. A copy never reads another copy. Live writes and catch-up for one set share that set's queue.

Fault injection is the plan's: `docker stop`, `docker start`, `docker pause`, volume removal, and the layer's `fault` cargo feature (drop one copy's connection, stop the writer after the k-th copy commits, commit on one copy only, fail the body on one copy once or every time). Profile `graph` is up. Dev is one graph node (`:28730`) and two search nodes (`:28731`, `:28732`). Each search node holds a copy of every shard, so pausing or stopping a search node pauses or stops every shard copy on it.

Terms. A **plain set** is a replica set that is neither a commit set nor a layout shard. The surrealastic tests use plain scratch sets on :28731 and :28732, with the `copies` and `ack` each scenario names. A shard's **other copy** is the second copy of the same shard set. **Another shard** is a different shard of the same database. Two copies are **divergent** when they hold a different `(lsn, fence)` at an `lsn` both hold. A copy whose log is a prefix of another copy's log is only **behind**.

Later steps stay where they are. Step 11 adds node states and the monitor. Step 12 places a copy on another node. Step 13 runs the three-copy graph cases (quorum takeover, Venus `lost` re-run, short of ack). Step 14 archives before trim and fills the Venus `rebuild` from backup.

## Summary

Mark **status** here and on the step together. Steps 1 (2026-11-11), 2, 3, 4 (2026-11-12), 5 (2026-11-24), and 6 through 9 (2026-11-29) are done. The parent step is done (2026-11-30). It needs a reaudit before step 11: [recover spec review](./recover-spec-review.md).

| # | id | Status | Adds | Scenarios |
| --- | --- | --- | --- | --- |
| [1](#1-catch-up) | `catch-up` | done | Move the existing catch-up onto the set's queue and lane, read only `_repl_log`, and start it on `gap at N`. | Catch-up, Batch, Wiped log kept, One in flight with catch-up |
| [2](#2-snapshot) | `snapshot` | done | Export and import, then catch up from `L0`. At most `REPL_MAX_BUILDS_PER_NODE` snapshots into one node. | Wiped trimmed, Fuzzy export, Build cap |
| [3](#3-occupied-lsn) | `occupied-lsn` | done | A body short of `ack` keeps its `lsn` until `ack` copies hold it. A copy that refuses a body another copy committed is `refused`; the committed copies are kept. | Occupied lsn, Refused copy |
| [4](#4-hole) | `hole` | done | An `lsn` nobody committed, sitting under a newer `lsn`, becomes an empty log row tagged `hole`. | Hole |
| [5](#5-takeover) | `takeover` | done | A new writer stores the fence before it chooses a reference or appends, then fills the other copy. | Fence first, Takeover |
| [6](#6-journal-storage) | `journal-storage` | done | Compare append-only segment journals with pruning against today's `_repl_log` in SurrealDB/RocksDB; decide whether to move replication journals off the data LSM. | Journal baseline, Journal catch-up, Journal prune |
| [7](#7-divergence) | `divergence` | done | A divergent copy of a set that is not a shard is snapshotted from the reference. A `refused` copy is checked (version, schema) and rebuilt. Steps in [divergence.md](./divergence.md). | Divergent, Rejected body, Schema drift, Rejected after rebuild |
| [8](#8-shard-repair) | `shard-repair` | done | A divergent, `refused`, or missing shard copy is refilled from the commit set. A new writer applies the queued commits in order. An acked shard entry whose only copy is gone is replayed from the commit set, not by rolling `applied_lsn` back. | Shard divergent, Shard refused, Rebuild, Queued takeover, Acked copy gone, No catch-up source |
| [9](#9-retention) | `retention` | done | Trim what every copy has applied, and anything past the retain limits. A shard behind that log is refilled. | Retention, Retention cap, Refill after trim |

## Steps

### 1. catch-up

| | |
| --- | --- |
| **n** | 1 |
| **id** | `catch-up` |
| **dependsOn** | `step-project` |
| **status** | done (2026-11-11) |

#### Adds

What exists since plan steps 4 and 5: the layout's probe loop (`probe_set`, every `REPL_PROBE_MS`) re-reads `_repl:state` of each `lagging` copy through `recover_copy`, and `replay_copy` brings an answering copy to the head. It sends entries from the writer's in-memory log (`Writer::remembered`) and fills what that log lacks with `fetch_log`, which range-reads `_repl_log:{from}..={to}` from an in-sync copy in `REPL_CATCHUP_BATCH` slices. Step 11's monitor adds node states on top of the probe and does not replace it.

This step changes how that catch-up runs, not whether it runs:

- **Onto the set's queue.** Replay sends go through the copy's lane in `writer.rs`, so a copy never has two entries in flight, and a live entry for that copy waits behind the catch-up batch ([issue 3](./steps-1-9-issues.md#3-catch-up-sends-bypass-the-copys-lane)). Today `replay_copy` calls `link::apply` from the probe task.
- **Only `_repl_log`.** Remove `remembered` and `trim_remembered`. Catch-up reads `_repl_log` after the copy's `applied_lsn` from an in-sync copy of that set, at most `REPL_CATCHUP_BATCH` (500) entries per range read, and sends each slice before reading the next instead of holding the whole range in memory.
- **Also on `gap at N`.** A live write that gets `gap at N` starts catch-up from N on the set's queue, without waiting for the next probe tick. The write path still does not dial ([issue 4](./steps-1-9-issues.md#4-the-write-path-dials-and-reconnects)): catch-up for a copy that does not answer stays on the probe.

Each entry is replayed as a guarded write, in `lsn` order. It keeps its own fence, and the current writer's fence is checked ([scale.md — guarded write](../scale.md#guarded-write)). At the head the copy becomes `in_sync` and rejoins the live stream. A wiped volume whose source is at most `REPL_CATCHUP_BATCH` ahead is replayed from 1, even while the log still starts at 1. Above that batch it is snapshotted and then caught up from `L0`, and a `joining` copy is snapshotted whenever the source is past 0 (audit D13).

#### Done

Catch-up moved from the layout into the writer (`crates/surrealastic/src/writer.rs`), so a plain set has it too.

- **Lane.** Each copy's lane takes two kinds of job: a live entry, or a catch-up. A catch-up job reads the copy's position, then `_repl_log:{from}..={to}` from another copy in `REPL_CATCHUP_BATCH` slices, and applies each slice before reading the next. The lane runs one job at a time, so a copy never has two entries in flight, and every live entry issued after the job is queued behind it.
- **While catching up.** A copy whose catch-up is queued stays `lagging` in `repl_copy`, so routers do not read it, but the writer keeps it as a write target. The lag limit does not apply to it. When the job reaches its head, the copy is `in_sync`: every later entry is already behind it on the lane. The writer now queues each live entry on its lanes under the same lock that issues the `lsn`, so lanes receive entries in `lsn` order.
- **Triggers.** A `gap` reply on a live write, including one that arrives after the ack, starts the copy's catch-up at once without dialing. The layout's probe catches up `lagging` copies that answer again, with issue 7's backoff. `Writer::catch_up(set)` and `Layout::catch_up(set)` start it on request.
- **Source.** The source is an in-sync copy first, otherwise the most advanced other copy. An entry the writer issued but the source has not committed yet is waited for (up to 8 s). An entry the source has already applied but whose log row is missing is not waited for: the job fails, because replay cannot help (the log was trimmed or the source wiped; that is a snapshot or a refill).
- **Copy at 0.** A new or wiped copy gets the replication tables (`ensure`) and the owner schema. It replays from 1 when it is not `joining` and the source is at most `REPL_CATCHUP_BATCH` ahead. Otherwise it is snapshotted and caught up from `L0` (audit D13).
- **Two fences.** The guard checks the sending writer's fence (`$wfence`) against `_repl:state.fence`. The entry keeps its own fence on the log row and in `applied_fence` ([scale.md — guarded write](../scale.md#guarded-write)). A live write sends both equal.
- **Removed.** `remembered`, `trim_remembered`, `note_caught_up`, `replay_copy`, `fetch_log`, and `recover_copy`, which dropped the socket before every recovery. A copy's in-memory position only moves forward.

Tests: `tests/recover.rs` (Catch-up, Batch, Wiped log kept) and `one_in_flight_with_catch_up` in `tests/layout_live.rs`, now with no `#[ignore]`. All surrealastic and venus-graph suites pass.

Deviations from the scenarios:

- **Wiped log kept** removes the set's database on :28732, not the node's volume. The volume also holds the dev fixture wiki's shards. For this set the effect is the same: its copy is gone while the log starts at 1. The next write's `gap at 0` alone brings it back; the test does not call `catch_up`.
- **Catch-up** checks the reads through a `fault`-only `Writer::catch_up_reads(set)`: exactly one read, `(N+1, head)`.

#### Do not

- Let one copy connect to another.
- Run catch-up and live writes for one set on different queues.
- Snapshot a copy that already holds a log prefix while the rows it still needs are in the log. An empty copy past `REPL_CATCHUP_BATCH`, and a `joining` copy whose source is past 0, are snapshotted even while lsn 1 is retained (audit D13).

#### Test scenarios

| Name | Pass |
| --- | --- |
| Catch-up | Plain set, copies 2, `ack` 1. Stop :28732, write an entry, start :28732. The writer finds :28732 answering at N. Only `_repl_log` entries after N are read from :28731 and replayed. Copy `in_sync`. Green. |
| Batch | :28732 misses 1 200 entries. Catch-up uses three range reads of at most 500. |
| One in flight with catch-up | Plan step 5's `one_in_flight_with_catch_up` passes with its `#[ignore]` removed: lane and catch-up sends counted together, never two in flight to one copy. |
| Wiped log kept | Remove :28732's volume while the log still starts at 1. The copies return by replay from 1, without a snapshot. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 2. snapshot

| | |
| --- | --- |
| **n** | 2 |
| **id** | `snapshot` |
| **dependsOn** | `catch-up` |
| **status** | done (2026-11-12) |

#### Adds

Used when an empty copy's source is more than `REPL_CATCHUP_BATCH` ahead, when a `joining` copy's source is past 0, when a copy is behind the oldest retained entry, and for a divergent copy of a set that is not a layout shard. An empty copy that is not `joining`, and whose source is at most one batch ahead, is replayed from 1 (audit D13). A divergent shard copy is refilled instead (step [8](#8-shard-repair)).

1. On an in-sync source, read `L0 = applied_lsn` and its `applied_fence`.
2. `GET /export` from the source.
3. Recreate the target database empty, then `POST /import`.
4. Set the target's `_repl:state` to `applied_lsn = L0`, `applied_fence` from the source, and `fence` equal to the current writer's fence.
5. Catch up from `L0`.

Writes may continue during the export. Replaying after `L0` covers that tail, because each body is safe to apply twice. At most `REPL_MAX_BUILDS_PER_NODE` (2) snapshots run into one node at once. The rest wait.

#### Done

- **Where.** Snapshot is part of the catch-up job on the copy's lane (`LaneCopy::snapshot` in `writer.rs`), so live entries still queue behind it. Catch-up reads the source's `_repl_log`. When the source has already applied the entry the copy needs but its log has no row for it (trimmed, or a new copy and the log no longer starts at 1), the job snapshots and then keeps catching up from `L0`. An empty copy more than `REPL_CATCHUP_BATCH` behind, and a `joining` copy whose source is past 0, are snapshotted the same way even while lsn 1 is retained (audit D13). A copy that already holds a prefix, and whose missing entries are still in the log, is replayed, never snapshotted. One snapshot per job at most.
- **Steps.** Take a build slot on the target node; read `L0` and its `applied_fence` on the source's live database; `GET /export` from that database; create a second database on the target node and `POST /import` into it (never import over rows); set `_repl:state` there to `applied_lsn = L0`, `applied_fence` from the source, `fence` = the writer's fence; switch `repl_copy.database` to that name only while this process holds the lease fence, then remove the previous database on that node. A switch that matches no lease row drops the new database and leaves the live one.
- **Never backwards.** The writer's memory of the source can be stale (the source was wiped too). If the source's real `L0` is below the entry the copy needs, the snapshot is refused before the target is touched. Plan step 5's `refill_applies_commits_after_l0` wipes both copies of a shard and caught a first version that did not check this.
- **HTTP.** `src/http.rs` is a minimal HTTP/1.0 client for these two endpoints: `surreal-ns` / `surreal-db` headers, Basic auth, body read to EOF, `rustls` for `https://` / `wss://` nodes. The SDK's WebSocket engine has no export or import, and enabling its HTTP engine would add `reqwest` and change the client pin step 1 of the plan checks.
- **Build cap.** `Cluster::build_slot(node)` is a semaphore per node with `REPL_MAX_BUILDS_PER_NODE` permits, shared by every set the process writes, and then a row in `repl_build`, so the cap holds across processes (review M8). Refills take a slot too. The rest wait for a slot.
- **Test hooks** (`fault`): `Cluster::hold_snapshots` / `snapshots_waiting` hold snapshots right after they read `L0`; `snapshots`, `builds_running`, `builds_peak` count them.

Tests in `tests/recover.rs`: Wiped trimmed, Fuzzy export, Build cap. The step 1 tests now also assert that no snapshot ran. As in step 1, "Wiped trimmed" removes the set's database on :28732 rather than the node's volume. "Fuzzy export" holds the snapshot after `L0` and lands 20 writes on :28731 before the export runs. "Build cap" holds three sets' snapshots into :28732: two run, the third waits for a slot, and the peak is 2.

#### Do not

- Import over a database that still has rows.
- Start a third snapshot into a node that already has two running.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Wiped trimmed | The test trims :28731's log with a range delete, so it no longer starts at 1 (retention is step [9](#9-retention)). Then it removes :28732's volume. The copies return by snapshot from :28731 plus catch-up, with the same `(applied_lsn, applied_fence)` and rows. |
| Fuzzy export | Writes continue during the export. After catch-up from `L0`, both copies have the same rows. |
| Build cap | Three snapshots into one node: never more than two at once. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 3. occupied-lsn

| | |
| --- | --- |
| **n** | 3 |
| **id** | `occupied-lsn` |
| **dependsOn** | `catch-up` |
| **status** | done (2026-11-12) |

#### Adds

`Ok(lsn)` is returned only when `ack` copies have committed that entry. While a body has committed on fewer copies than `ack` and a resend can still succeed, that `lsn` stays occupied and the same entry is resent. A copy that already has it answers `already`. The caller does not submit a second body.

A copy refused the body when its transaction failed with anything other than a guard reply (`fenced`, `gap`, `divergent`), a transport error, or a resource error (disk full, memory, transaction size). A transport or resource error can be resent; that copy is `lagging`. Every copy checked the same `(prev, prev_fence)` and a body gives the same result on every copy, so when another copy committed the entry, the refusing copy does not hold the state its log claims ([scale.md — refused body](../scale.md#refused-body)). It becomes `refused`: no resend, no reads, no backoff loop. The copies that committed are kept, never restored to `prev`. The `lsn` stays occupied, and when the copies left cannot meet `ack` the call waits. Repair is step [7](#7-divergence) (step [8](#8-shard-repair) for a shard copy); until then a `refused` copy stays out and the set is yellow or red. When every copy refused the body, the body is bad: the head rolls back when this `lsn` is still the tip, and the caller receives the error. `lost` is not called. Tests make one copy refuse a body with the `fault` feature's "fail the body on one copy".

#### Done

In `crates/surrealastic/src/writer.rs`:

- **Replies.** Each copy's answer is classified: committed (`ok`, `already`); resend (transport, resource, or `gap`); refused (any other error); out (`divergent`, repaired in step 7); fenced. Resource errors are `no space left`, `disk full`, `out of memory`, `cannot allocate`, `transaction (is) too large`, `too many open files`.
- **Occupied lsn.** When at least one copy committed and fewer than `ack` did, the set's `occupied` holds that lsn. `write` waits at that gate before it issues a new lsn. A spawned task settles the entry, so a caller that stops waiting does not leave the set stuck. Each probe interval it resends the same entry to the copies that may still take it, including copies that were already `lagging` (a `gap` on resend starts catch-up from a copy that committed). It returns `Ok(lsn)` once `ack` copies hold it.
- **Refused.** Once a copy committed, every copy that rejected the body is `refused`, in memory and in `repl_copy`. A rejection that arrives after the ack (a shard, `ack` 1) does the same. A refused copy gets no live entries, no resend, no probe or explicit catch-up, and no reads. The copies that committed are never restored. With too few copies left for `ack`, the task waits for a repaired copy (step 7) to reach the lsn.
- **Nobody committed.** When no copy committed, the entry never became history: the head rolls back if it is still the tip, and the caller gets the error (the body's rejection, or `acked 0 of N`). Copies missed on transport stay `lagging`; no copy is `refused`; `lost` is not called. This applies both when every copy rejected the body and when every miss was transport. The lsn is not occupied, so a layout shard write with all copies down still fails fast and stays queued. An lsn under an already issued successor is step 4. Amended 2026-12-06 (audit D1): "no copy committed" here means every copy **rejected** the body. A transport miss with no answer is the unknown case of [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack): the lsn stays occupied and the same body is resent; the head does not move back over a sent lsn. The code still rolls back on an all-transport miss ([audit C1](./scale-audit.md#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there)).
- **Postgres.** `repl_copy.state` also allows `refused` and `failed` (step 7 uses `failed`). The migration drops and re-adds `repl_copy_state_check`.
- **Fault hooks** (`fault`): `Cluster::set_fault(set, node, Fault)` with `DropReplyOnce` (applies, reply lost), `DropConnection`, `RejectBodyOnce`, `RejectBodyAlways`, `ResourceOnce`; and `Cluster::sends_to(set, node)`, a send count per copy.

This replaces issue 7's interim backoff for a refused body: there is no retry loop. The layout probe skips `refused` and `failed` copies. The backoff stays for other recovery failures (for example a guard reply during catch-up).

Tests in `tests/recover.rs`, beyond the two scenarios, for each case: `occupied_lsn_resend_already` (reply lost, resend answers `already`, same lsn); `occupied_lsn_holds_the_set` (connection down: the call waits, a second write gets no new lsn, both return in order once the copy answers); `resource_error_is_resent`; `refused_copy` (the scenario); `all_copies_refuse` (head rolls back, the next write takes the same lsn); `nobody_committed_rolls_back`; `late_refusal_after_ack`. Plan step 5's `rejected_body_backs_off` became `refused_shard_copy_is_left_alone`, and with step 8 `refused_shard_copy_is_refilled` (the copy is refilled from the commit set, not left alone). The step 2 helper now waits for :28731 to hold every entry before it trims, because `ack` 1 returns on the fastest copy.

#### Do not

- Allocate a new `lsn` while a body that committed on fewer copies than `ack` is still on a copy.
- Call `lost` for a body that never became history.
- Restore a copy that committed a body to `prev` because another copy refused it.
- Resend a refused body on the probe timer.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Occupied lsn | Plain set, copies 2, `ack` 2. Drop :28732's connection while it applies an entry (transport). The lsn stays occupied, no new lsn is issued, and the call returns `Ok` once :28732 answers `already` or `ok`. |
| Refused copy | Plain set, copies 2, `ack` 2. :28732 fails the body every time. :28731 commits it and keeps it: its `applied_lsn` does not go back. :28732 is `refused`, and over 3 s at a 200 ms probe it is sent nothing. The call has not returned. When both copies fail the body, the head rolls back and the caller receives the error. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 4. hole

| | |
| --- | --- |
| **n** | 4 |
| **id** | `hole` |
| **dependsOn** | `occupied-lsn` |
| **status** | done (2026-11-12) |

#### Adds

When every copy rejected an entry and a newer `lsn` is already issued, commit an empty `_repl_log` row at the failed `lsn` with tag `hole`, then resend the successors. The head rolls back only when that `lsn` is still the tip and nobody committed it. `lost` ignores `hole`.

#### Done

In `crates/surrealastic/src/writer.rs`:

- **Hole.** When every copy the entry went to rejected the body and the lsn is no longer the tip, the writer commits an empty entry at the same lsn: same `prev` and `prev_fence`, the writer's fence, tag `HOLE_TAG` (`"hole"`, exported for owners whose `lost` must skip it), empty body. It goes to every copy that is not `refused` or `failed`, through the lanes, and is resent each probe interval until `ack` copies hold it. Then the failed write returns its error. The rejected body is never written. At the tip, the head rolls back as in step 3.
- **Successors wait.** Each set tracks its `unsettled` lsns (issued, not yet resolved); a guard clears an lsn however its write ends, including a caller that stops waiting. A successor whose copies all answer `gap` while an earlier lsn is unsettled is short, not failed. It occupies its lsn and resends its own entry each probe interval; once the hole lands, the resend applies. With no unsettled lsn below it, and every copy still behind, it gives up with an error instead of looping.
- **No catch-up into a hole.** A `gap` does not start catch-up while an earlier lsn is unsettled: no copy has that row yet, and its write fills it.
- **Occupied** became a set of lsns, since several successors can be short at once.
- **Replay.** A hole is a normal log row, so catch-up replays it like any entry.
- **Fault hook:** `Fault::RejectBodySlowOnce` rejects the next body after 300 ms, so a newer lsn is issued while it is in flight.

Tests in `tests/recover.rs`: `hole` (the scenario), `hole_under_two_successors` (5 and 6 both wait and land in order), `hole_replays_in_catch_up` (`ack` 1 with :28732 down: the hole lands on :28731, and :28732 replays it later). The tip case is step 3's `all_copies_refuse`. With the hole branch switched off, `hole` fails.

Limit: the hole is used only when every copy **rejected** the body. When nobody answered `ok` because of transport errors, a copy may still have committed after its timeout, and a hole at the same lsn and fence would be taken as `already` while hiding a different body. That entry rolls back only at the tip; under an issued successor the successors give up, and the writer re-derives the head in process (`rederive_head`): it reads `_repl:state` on every copy it reaches, resets the head to the highest `(applied_lsn, applied_fence)`, and catches up the copies behind it, as a takeover would ([step 5](#5-takeover)). A rederive that reaches no copy keeps the head and marks the set; the next write, `gap`, or catch-up of that set runs it again, so the set does not stay wedged until a takeover.

#### Do not

- Leave an `lsn` with no `_repl_log` row under an issued successor.
- Fill the hole with the body that was rejected.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Hole | Two overlapping writes. The older body fails on every copy after the newer lsn is issued. An empty `_repl_log` row with tag `hole` occupies the older lsn, the newer body commits after it, and both copies have a contiguous log. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 5. takeover

| | |
| --- | --- |
| **n** | 5 |
| **id** | `takeover` |
| **dependsOn** | `catch-up`, `occupied-lsn` |
| **status** | done (2026-11-24) |

#### Adds

On claim, read `_repl:state` from `copies − ack + 1` copies when `ack > 1`, otherwise from every reachable copy. With fewer answers than that, the set's writes wait. Store the new fence on each copy in that read before any data entry and before the reference is chosen:

```surql
UPDATE _repl:state SET fence = $fence WHERE applied_lsn = $seen AND fence < $fence;
```

Zero rows means the row moved, so read it again. Continue only when each of those copies has the new fence and `applied_lsn` is unchanged since the fence write.

On a set that is not a layout shard, the highest `(applied_lsn, applied_fence)` in that stable read set is the reference. Propagate its last entry to the other copies before any new `lsn`. A `lagging` copy is not the reference while enough others answer. On a shard it is: the higher tip is valid history even when Postgres still says `lagging`. A copy behind the reference is caught up from the reference's `_repl_log`. A copy that already holds that head is a live target again.

On a layout shard, a copy that is only behind another copy is caught up from that copy's `_repl_log`. Every shard entry follows an acked commit, so the higher copy's history is valid. Divergent shard copies are step [8](#8-shard-repair).

A shard copy that missed the claim (unseen) is read again before the next lsn. When it answers above the head and its `_layout:cursor` is past the head copy's, it has applied a commit the head copy lacks, and the queue (which starts after the highest cursor) will not send that commit again. It becomes the reference, and the head copy catches up from its `_repl_log`. When its cursor is not past the head copy's, its extra entries carry no commit the head copy lacks: the head stays, the next entry finds it `divergent`, and it is refilled (step 8).

Propagation and catch-up after the fence write send each entry with its own fence and check the new writer fence, so a copy that already stores the new fence accepts the entry.

#### Done

Claim runs this inside `load_set` (`writer.rs`), so the fence is stored and any copy behind the reference is filled before the claim returns and before a new lsn can be issued. A set with no copies (the lease test) returns at once.

- **Read set.** `ack > 1` waits until `copies − ack + 1` copies answer. `ack` 1 reads every reachable copy (a live write may have committed on only one); a copy that misses one pass is retried, and is left out only after two failures once another copy has answered. A down copy does not block the claim. A database that does not exist yet reads as position 0 and has no row to fence; `Layout::open` still claims before `ensure` creates `_repl:state`. Live writes still return on one commit.
- **Amended 2026-12-06 (audit D15, D11, D8).** The read set counts only copies that are not `joining` and that hold a `_repl:state` row; an empty copy counts only when every configured copy answers empty. A set short of its majority no longer blocks `Layout::open`: the claim returns with that set's writes gated, and `serve` starts the router and the monitor first. A configured copy outside a read set that restarted at 0, whose Postgres `applied_lsn` is above 0, is `failed` as `survivor` and never rebuilt. The rules are in [scale.md — writer takeover](../scale.md#writer-takeover); the code change is [audit C2](./scale-audit.md#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference) and [H9](./scale-audit.md#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything).
- **Amended 2026-12-21 (audit D17).** On an `ack` 1 set, a state read that timed out is not an answered-empty read, and the claim does not conclude a restart while a live member's read is outstanding. A catch-up that returns at head 0 leaves the copy `joining`. `ack` and the unseen escape count only a copy that is `in_sync` above lsn 0 and holds a `_repl:state` row. The code change is [audit H20](./scale-audit.md#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies).
- **Fence first.** Each answered copy gets `UPDATE _repl:state SET fence = $fence WHERE applied_lsn = $seen AND fence < $fence` (`link::advance_fence`). Zero rows, or a re-read whose `applied_lsn` or `fence` does not match, reads that copy again. A fence already higher than this writer's stops the claim. The reference is chosen only from that stable read. Amended 2026-12-06 (audit D5): a stored fence more than `1 << 20` above the lease fails the claim instead of raising it, and a copy whose `applied_lsn` keeps moving through the fence write is bounded by `REPL_DOWN_MS`, then treated as unseen ([scale.md — Postgres tables](../scale.md#postgres-tables); code: [audit H6](./scale-audit.md#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever)).
- **Reference.** Highest `(applied_lsn, applied_fence)`. On a set that is not a shard, a `lagging` copy is left out while enough copies that are not `lagging`, `refused`, or `failed` answered. On a shard that copy is included: `lagging` is not "lower lsn", and a lagging copy that is actually behind still loses. `refused` and `failed` never win. A copy in the read set that holds the chosen head — the lsn **and** the fence — is `in_sync` again in memory and in `repl_copy`; a copy at the head lsn with a different fence is divergent and is marked `failed`, so it is neither a write target nor a catch-up source.
- **Fill.** Each read-set copy behind that head is caught up from the reference's `_repl_log` before `load_set` returns. The head copies are marked `in_sync` first, so the fill reads the reference. Catch-up already sends the entry's own fence and checks the new writer fence. A shard fill that fails while the reference still answers keeps the head; the copy stays `lagging` for the probe. Only a reference that stopped answering moves the head to the highest remaining copy; a copy that still holds the abandoned tip is `failed` and left for step 8, and a dead reference that merely ties the new head is `lagging`, not a write target. The recheck after the first pass applies the same rule: a source that stops answering between the two passes is abandoned, and the remaining copies are rechecked.
- **Shard.** `layout::is_shard_set` matches the set id against `layout_db`. A shard copy is filled only when it is a prefix: its tip is 0, or the reference's `_repl_log` row at that lsn carries the same fence. A different fence is divergence and is left for step 8.

Tests in `tests/recover.rs`: `fence_first`, `takeover`, `ack_1_claim_reads_every_reachable_copy`, `copy_at_the_head_is_a_live_target`, `a_divergent_tip_is_quarantined`. `read_set_is_a_quorum_and_skips_a_lagging_reference` covers the read-set size, the non-shard lagging exclusion, and the shard exception. `tests/layout_live.rs` `lagging_ahead_shard_is_the_reference` covers a lagging shard tip, `a_failed_fill_keeps_an_answering_reference` a failed fill with a live reference, and `a_gone_reference_abandons_the_tip` the fallback with the abandoned tip quarantined.

#### Do not

- Append a data entry before the new fence is stored on the read set.
- Pick a lagging copy as the reference of a set that is not a shard, while enough others answer. On a shard the higher tip is the reference even when Postgres says `lagging`.
- Catch a divergent shard copy up from its other copy's `_repl_log` (step [8](#8-shard-repair)).

#### Test scenarios

| Name | Pass |
| --- | --- |
| Fence first | After claim and before the first data entry, every copy in the read set has `_repl:state.fence` equal to the new fence. An entry that still carries the old fence is refused `fenced` and does not advance `applied_lsn`. |
| Takeover | Plain set, copies 2, `ack` 1. Stop the writer after :28731 committed an entry and before :28732 did. A second process claims the lease, stores the new fence on both copies with `applied_lsn` unchanged, picks :28731 as reference, and fills :28732. :28732 accepts that old-fence entry under the new writer fence. No acked entry is missing. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 6. journal-storage

| | |
| --- | --- |
| **n** | 6 |
| **id** | `journal-storage` |
| **dependsOn** | `takeover` |
| **status** | done (2026-11-29) |

#### Adds

`_repl_log` is an append-only history with a prune, stored today as one SurrealDB row per `lsn` in the same RocksDB file as the data ([scale.md — the log](../scale.md#the-log)). The row, the data, and `_repl:state` commit in one transaction. Retention deletes a range (`DELETE _repl_log:..=$upto`). Catch-up range-reads the rows over the WebSocket.

This step measures a second store before divergence and retention are built on top of the current one. The candidate is an append-only segment journal on the copy's volume: entries appended in `lsn` order, pruned by dropping whole segments once every copy of the set has applied past that segment. The guard, the fence, and the catch-up rules stay. A copy that is behind still replays history. A divergent or missing shard copy is still refilled from the commit set (step [8](#8-shard-repair)).

Run the same workload against both stores, on one search node, profile `graph`:

- **Write.** 10 000 small entries, then 200 entries at the 4 MiB cap. Record wall time, bytes on disk after the run, and bytes written.
- **Catch-up.** One copy 1 200 entries behind (the Batch case). Record time from `gap` to `in_sync`, and bytes read from the source.
- **Prune.** Delete history through the point every copy has applied, about 100 000 entries. Record time and bytes left on disk.

The segment journal wins when catch-up or prune is at least twice as fast, or the journal uses at most half the disk, and the existing catch-up, takeover, and guard tests still pass. A win on prune alone is enough to switch the journal. A win that breaks the one-transaction rule is not a win.

On a win, move every append-only replication journal off the data LSM:

- `_repl_log` on a plain set, a graph set, the commit set, and each shard set.
- `_layout_commit` on the commit set. It is the same shape: one row per commit `lsn`, read as a range after a cursor, pruned by retention.

Leave mutable tables where they are. `_layout_item`, `_repl:state`, shard rows, and the graph are not journals. Postgres stays the map.

The replacement has to keep today's crash rule: a copy never has the data of an entry without that entry's journal row, or a journal row without the data. The guarded body still runs inside the SurrealDB transaction. Record the chosen way to publish the journal row in that same commit (the transaction writes the segment, or the segment is published only after the commit and a crash rebuilds it from the copy). Catch-up reads the segment from the reference. `prefix_of` still compares `(lsn, fence)`.

On no win, record the three pairs of numbers in this step and leave `_repl_log` and `_layout_commit` in RocksDB. Either result finishes the step.

#### Measured

`cargo run -p surrealastic --release --bin journal_bench` on :28731, 2026-11-29. The segment journal is `Journal` in `journal.rs` (one file per segment, 500 entries or 8 MiB, sync each append, prune by deleting the file). RocksDB is `_repl_log` in `search.db`. Each entry is one commit.

| Workload | Segment | RocksDB |
| --- | --- | --- |
| Write. 10 000 small entries, then 200 entries of 4 MiB. | 46.1 s. 839 275 894 bytes on disk, the same number written. | 24.0 s. `search.db` grew 802 777 912 bytes. 840 947 788 bytes sent. |
| Catch-up. 1 200 entries, batches of 500, from the source until the target holds the tip. | 5.8 s. 48 093 bytes read from the source files. | 0.54 s. 215 166 response bytes. |
| Prune. 100 000 entries every copy has applied, 10 left after them. | 26 ms. 200 files removed, 430 bytes left, only `.seg` files, catch-up reads lsn 100 001. | 7.9 s for `DELETE _repl_log:..=100000`. `search.db` was 20 375 088 bytes larger after the fill and the delete; the range delete did not return that space. The 10 tail rows are still readable. |

Prune is the win: about 300 times faster, and the files that remain are the tail. Catch-up is slower on the segment journal. The write uses more disk, not half.

That prune win does not switch the store. The guarded body commits inside the SurrealDB transaction. The transaction cannot append an external segment, and publishing the segment after the commit can leave the data of an entry with no journal row. A crash cannot rebuild that history from the current rows. A win that breaks this rule is not a win. `_repl_log` and `_layout_commit` stay in RocksDB. Catch-up, takeover, and the guard are unchanged. `batch` still runs on this store.

#### Do not

- Change the guard, the fence, or who may be a catch-up source.
- Let a copy read another copy's segment. The writer still reads it.
- Prune an entry a copy has not applied, or prune by tombstone inside a segment.
- Move `_layout_item`, `_repl:state`, or the data tables.
- Start the replacement before the three measurements are written down.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Journal baseline | The write workload above, both stores, with wall time and bytes recorded. |
| Journal catch-up | The 1 200-entry catch-up, both stores, with time to `in_sync` and bytes read recorded. Existing `batch` still passes on the store this step keeps. |
| Journal prune | The 100 000-entry prune, both stores, with time and bytes left recorded. A segment prune drops files and leaves no tombstones. The kept store still feeds catch-up from the oldest remaining entry. |

- **How:** a `fault`-free bench binary under `crates/surrealastic`, plus `cargo test -p surrealastic --test recover --features fault` on the store the decision keeps.

### 7. divergence

| | |
| --- | --- |
| **n** | 7 |
| **id** | `divergence` |
| **dependsOn** | `journal-storage`, `snapshot` |
| **status** | done (2026-11-29) |

#### Work

[Divergence](./divergence.md). Five steps, in order. Step 2 of this plan already builds a copy by export and import; these steps stop that snapshot after each stage and then use it on a divergent copy and on a `refused` copy. Each step's scenarios are its own tests.

| # | Step | Adds |
| --- | --- | --- |
| 1 | [Snapshot stages](./divergence.md#1-snapshot-stages) | Stop after `L0`, after the export, after the empty database, and after the state write. Check each stop on the trimmed-log rebuild. |
| 2 | [Detect](./divergence.md#2-detect) | A prefix is catch-up. An extra tail stays off the reference. |
| 3 | [Plain rebuild](./divergence.md#3-plain-rebuild) | Snapshot a divergent copy that is not a shard, and check the empty database while the extra row is still what is being deleted. |
| 4 | [Commit lost](./divergence.md#4-commit-lost) | On a commit set, `lost` runs before the database is removed. `hole` is skipped. |
| 5 | [Refused](./divergence.md#5-refused) | Version, then schema, then one data snapshot. A second refusal is `failed`. |

#### Adds

The common point is the highest `lsn` where the copy and the reference agree on `(lsn, fence)`. An entry that the read set can ack without stays on its copy, and that copy's next write fails the guard. A divergent copy of a set that is not a layout shard is snapshotted from the reference. On a commit set, the tags past the common point go to `lost(set, tags)` before the snapshot, skipping `hole`. A plain set is its own source of truth, so the owner is not called. The Venus `lost` hook and the three-copy re-run are [step 13](./plan.md#13-step-graph-copies).

A `refused` copy (step [3](#3-occupied-lsn)) is repaired in order ([scale.md — refused body](../scale.md#refused-body)). Version: a SurrealDB version that differs from a copy that committed makes it `failed`, with no rebuild. Schema: run `ensure` on every copy of the set and compare normalized `INFO FOR DB` with a committed copy; when `ensure` changed the refused copy, resend the entry once, and if it applies the copy catches up. Data: otherwise snapshot it from a copy that committed. `lost` is not called, because its log has no entry the reference lacks. A rebuilt copy that refuses the same entry again is `failed`, and the writer stops sending to it. A waiting call returns `Ok` once `ack` copies hold the entry.

#### Done

The five steps in [divergence.md](./divergence.md) are done (2026-11-29). A copy whose log is a prefix is caught up. A divergent copy of a set that is not a shard is snapshotted from the reference into a second database. The extra row stays on the live database until the switch, and the imported database never has it. On a commit set, `lost` runs while that tail is still on the live database, before it is removed, and skips `hole`. A plain set does not call the owner. A `refused` copy is checked in order: version, then schema (`INFO FOR DB` plus each table's `INFO FOR TABLE`), then one snapshot. A second refusal of the same entry is `failed`. A version mismatch does not snapshot. A divergent or refused shard copy is not snapshotted; it stays `failed` or `refused` until [step 8](#8-shard-repair) refills it from the commit set. A shard copy that is only behind, past its other copy's log, is snapshotted from that copy (review L1, D13).

#### Do not

- Catch the extra tail up onto the reference.
- Pass the tag `hole` to `lost`.
- Call the owner for a set that is not the commit set.
- Restore the copies that committed a body to repair a `refused` copy.
- Rebuild a `refused` copy whose SurrealDB version differs from the copies that committed.

#### Test scenarios

Each row lives on its step in [divergence.md](./divergence.md). Run a step's own How line while that step is in progress.

| Step | Scenarios |
| --- | --- |
| [1 Snapshot stages](./divergence.md#1-snapshot-stages) | L0 before export, Empty database, State is L0, Source too low, Catch-up from L0 |
| [2 Detect](./divergence.md#2-detect) | Behind is catch-up, Common point, Divergent tip |
| [3 Plain rebuild](./divergence.md#3-plain-rebuild) | Extra row gone, Divergent, Not a shard |
| [4 Commit lost](./divergence.md#4-commit-lost) | Lost before remove, Hole skipped, Plain owner |
| [5 Refused](./divergence.md#5-refused) | Version mismatch, Schema drift, Schema already matches, Rejected body, Rejected after rebuild |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 8. shard-repair

| | |
| --- | --- |
| **n** | 8 |
| **id** | `shard-repair` |
| **dependsOn** | `takeover` |
| **status** | done (2026-11-29) |

#### Adds

A search shard does not repair from another shard. A divergent shard copy is emptied and refilled from `_layout_item` and `_layout_commit`. Its other copy's `_repl_log` is not read. A replay of `_layout_commit` after a shard's cursor writes only to copies that are not `refused` or `failed`, and each copy takes only the commits after its own cursor. The writer continues from the copy that can still ack. A copy that is only behind is caught up (step [5](#5-takeover)), not refilled. A shard with no copy left is refilled from `_layout_item` by step 5's refill. The owner is not called.

Shards ack on 1, so an acked shard entry may exist on only one copy. If that copy does not answer (the host is gone), the claim's read set is the remaining copy and the head is that copy's `applied_lsn`. Catch-up does not read the missing copy. The writer does not write a lower `applied_lsn` onto any copy, and it does not invent the missing `_repl_log` row. It applies `_layout_commit` after that copy's `_layout:cursor`, the same ordered replay as queued takeover. The commit set already holds the item. A plain or graph set has no second source: an acked write that lived only on the missing copy is gone; `lost` is not called for a host that never answers.

On takeover, the new writer reads each shard's `_layout:cursor` and applies `_layout_commit` after it, in order. A delete is in that list. Step 5 of the plan already rebuilds the queue this way on start; this step makes it part of takeover. The same replay covers a remaining shard copy whose cursor is behind the commit head because the copy that acked the shard entry is gone. A same-process writer whose catch-up has no source (the copy that acked is gone) rederives the head from reachable copies, then this replay — it does not roll `applied_lsn` back and does not invent a `_repl_log` row. A commit set with no copy left calls `rebuild(set)`. What the Venus hook restores is [step 14](./plan.md#14-step-backup).

A `refused` shard copy is repaired the same way as in step [7](#7-divergence), except that its data step empties it and refills it from `_layout_item` and `_layout_commit`, never from its other copy. Shards ack on 1, so the write already returned; only the copy is repaired.

#### Done

A divergent shard copy is emptied and refilled from `_layout_item` and `_layout_commit`. The other copy's `_repl_log` is not the source, and the owner is not called. A copy that is only behind is caught up. A `refused` shard copy is checked (version, then schema) and then refilled the same way; the copy that acked is left as it is.

A stopped host is not an unseen copy, so the claim's read set is the copy that answers. Takeover applies `_layout_commit` after that copy's cursor. A catch-up whose source does not answer rederives the head from the copies that answer and applies the same tail, without a new `_repl_log` row and without writing `applied_lsn` backwards. A commit set whose every copy is gone calls `rebuild` once. Queued commits are applied in order from each shard's cursor after the next writer claims the lease.

#### Do not

- Read another shard, or a divergent copy's other copy's `_repl_log`.
- Refill a shard copy that is only behind.
- Call the owner for a shard refill.
- Apply queued commits out of commit order.
- Write a lower `applied_lsn` onto a copy that still holds a higher tip.
- Catch a remaining copy up from a copy that did not answer.
- Call `lost` for a host that never answers.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Shard divergent | One copy of shard 1 commits an entry under the old fence, and the writer stops. Pause that copy's node, take over, write one commit, resume. The resumed copy replies `divergent`. It is emptied and refilled from `_layout_item` and `_layout_commit`, and ends with the same rows and cursor as its other copy. Neither its other copy's `_repl_log` nor shard 0 is read. The owner hook is not called. When both copies are reachable at takeover, the copy that is only behind is caught up from the other copy, and nothing is refilled. |
| Shard refused | The shard 1 copy on :28732 fails a body once. The write acks on :28731. The :28732 copy is `refused`, then emptied and refilled from the commit set, and ends with the same rows and cursor as :28731. Its other copy's `_repl_log` is not read, and :28731 is never rolled back. |
| Rebuild | Wipe every copy of a two-copy scratch commit set. A recording owner receives `rebuild(set)` once. No shard is read. |
| Queued takeover | Pause both search nodes, write two commits, stop the writer. A second process claims the lease. When the nodes resume, it applies both commits to every shard in order from its cursor. |
| Acked copy gone | Shard, `ack` 1. Commit an entry on :28732 only, then stop that node so it never answers. Take over. Head is :28731's tip. :28731 is brought forward from `_layout_commit` after its cursor, not by catching up from :28732. No copy's `applied_lsn` is written backwards. The owner hook is not called. |
| No catch-up source | Shard, `ack` 1, same writer. Commit an entry on :28732 only so the write returns. Stop :28732. Catch-up of :28731 has no source. The writer rederives the head from :28731, does not write `applied_lsn` backwards, and applies `_layout_commit` after :28731's cursor (queued apply / refill tail). :28731 ends with that commit's body and cursor. The owner hook is not called. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 9. retention

| | |
| --- | --- |
| **n** | 9 |
| **id** | `retention` |
| **dependsOn** | `snapshot`, `shard-repair`, `journal-storage` |
| **status** | done (2026-11-29) |

#### Adds

Delete `_repl_log` through the lsn before the one every copy of that set has applied, on the store [step 6](#6-journal-storage) kept, so that tip row stays and a later claim can still compare it. A count or age limit still deletes that row once the limit has passed it. Also delete anything past `REPL_LOG_RETAIN` (the newest 1M entries) or `REPL_LOG_RETAIN_SECS` (24 h), whichever limit is hit first. A segment journal prunes by dropping segments; the RocksDB journal prunes by range delete. The writer runs retention for a set on claim, after a catch-up reaches the head, and every `REPL_CATCHUP_BATCH` entries written. Step 11's 30 s sweep also runs it. Tests call it directly.

A copy behind the oldest remaining entry returns by snapshot; for a shard copy that source is its other copy (review L1, D13). `_layout_commit` keeps every commit after the lowest shard cursor, bounded by the same limits (review H4). A shard whose cursor is below the oldest `_layout_commit` row is refilled from `_layout_item` into empty databases, then catches up from `L0`.

Until step 14 adds the archive, `venus-graph serve` does not trim a graph commit set’s `_repl_log`. The scratch commit sets in the tests are trimmed. Graph archive before trim is [step 14](./plan.md#14-step-backup). Amended 2026-12-06 (audit D9): `_layout_commit` on a graph commit set is trimmed by its own floor, as [scale.md — log retention](../scale.md#log-retention) says; the code still returns early for both tables ([audit H14](./scale-audit.md#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)).

#### Done

`_repl_log` is deleted through the lsn before the one every copy has applied, so the tip row stays, and through anything past `REPL_LOG_RETAIN` or `REPL_LOG_RETAIN_SECS`, whichever limit is reached first. A limit that has passed the tip deletes that row too. Each copy that answers does it with one range delete. The writer runs that on claim, after a catch-up reaches the head, and every `REPL_CATCHUP_BATCH` entries written. A copy behind the oldest remaining entry returns by snapshot. `_layout_commit` keeps every commit after the lowest shard cursor, bounded by the same limits (review H4); a shard whose cursor is below the oldest `_layout_commit` row is emptied and refilled from `_layout_item`, then catches up from `L0`. `venus-graph serve` does not trim a graph commit set. The scratch commit sets in the tests are trimmed.

#### Do not

- Trim entries a reachable copy has not applied, unless they are past the retain limits.
- Replay a shard from commit `_repl_log` entry 1.
- Wait for a shard cursor before trimming the commit set.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Retention | After every copy applies 100 entries, each copy deletes them with one range delete. With :28732 down, the entries it lacks stay until a retain limit. |
| Retention cap | With `REPL_LOG_RETAIN=50` and :28732 down, the log keeps the newest 50. :28732 returns by snapshot. |
| Refill after trim | Stop both search nodes, write, and trim the commit set past the shard cursors, then start them. Each shard is refilled from `_layout_item` into empty databases, then catches up. A doc deleted during the outage is gone, and no `_repl_log` read goes below `L0`. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

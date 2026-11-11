# Recover

Subplan of [step 10](./plan.md#10-step-recover). Eight steps, in order. A step starts when its `dependsOn` step is done. The accept rules are the scenarios under that step. Encode those scenarios as tests where the How line names a command. Do not add scenarios.

The writer is the only process that moves log entries. A copy never reads another copy. Live writes and catch-up for one set share that set's queue.

Fault injection is the plan's: `docker stop`, `docker start`, `docker pause`, volume removal, and the layer's `fault` cargo feature (drop one copy's connection, stop the writer after the k-th copy commits, commit on one copy only, fail the body on one copy once or every time). Profile `graph` is up. Dev is one graph node (`:28730`) and two search nodes (`:28731`, `:28732`). Each search node holds a copy of every shard, so pausing or stopping a search node pauses or stops every shard copy on it.

Terms. A **plain set** is a replica set that is neither a commit set nor a layout shard. The surrealastic tests use plain scratch sets on :28731 and :28732, with the `copies` and `ack` each scenario names. A shard's **other copy** is the second copy of the same shard set. **Another shard** is a different shard of the same database. Two copies are **divergent** when they hold a different `(lsn, fence)` at an `lsn` both hold. A copy whose log is a prefix of another copy's log is only **behind**.

Later steps stay where they are. Step 11 adds node states and the monitor. Step 12 places a copy on another node. Step 13 runs the three-copy graph cases (quorum takeover, Venus `lost` re-run, short of ack). Step 14 archives before trim and fills the Venus `rebuild` from backup.

## Summary

Mark **status** here and on the step together. All eight are pending.

| # | id | Status | Adds | Scenarios |
| --- | --- | --- | --- | --- |
| [1](#1-catch-up) | `catch-up` | pending | Replay `_repl_log` after a gap, `REPL_CATCHUP_BATCH` entries at a time, on the set's queue. | Catch-up, Batch, Wiped log kept |
| [2](#2-snapshot) | `snapshot` | pending | Export and import, then catch up from `L0`. At most `REPL_MAX_BUILDS_PER_NODE` snapshots into one node. | Wiped trimmed, Fuzzy export, Build cap |
| [3](#3-occupied-lsn) | `occupied-lsn` | pending | A body short of `ack` keeps its `lsn` until `ack` copies hold it. A copy that refuses a body another copy committed is `refused`; the committed copies are kept. | Occupied lsn, Refused copy |
| [4](#4-hole) | `hole` | pending | An `lsn` nobody committed, sitting under a newer `lsn`, becomes an empty log row tagged `hole`. | Hole |
| [5](#5-takeover) | `takeover` | pending | A new writer stores the fence before it chooses a reference or appends, then fills the other copy. | Fence first, Takeover |
| [6](#6-divergence) | `divergence` | pending | A divergent copy of a set that is not a shard is snapshotted from the reference. A `refused` copy is checked (version, schema) and rebuilt. | Divergent, Rejected body, Schema drift, Rejected after rebuild |
| [7](#7-shard-repair) | `shard-repair` | pending | A divergent, `refused`, or missing shard copy is refilled from the commit set. A new writer applies the queued commits in order. | Shard divergent, Shard refused, Rebuild, Queued takeover |
| [8](#8-retention) | `retention` | pending | Trim what every copy has applied, and anything past the retain limits. A shard behind that log is refilled. | Retention, Retention cap, Refill after trim |

## Steps

### 1. catch-up

| | |
| --- | --- |
| **n** | 1 |
| **id** | `catch-up` |
| **dependsOn** | `step-project` |
| **status** | pending |

#### Adds

A copy is caught up when it replies `gap at N`, or when it is `lagging` and answers again. The writer re-reads `_repl:state` of each `lagging` copy every `REPL_PROBE_MS`. A copy that answers is caught up from its `applied_lsn`. Step 11's monitor adds node states on top of this and does not replace it.

Read `_repl_log` after N from an in-sync copy of that set. Each range read takes at most `REPL_CATCHUP_BATCH` (500) entries. Replay each entry as a guarded write, in `lsn` order, on that set's queue. The entry keeps its own fence, and the current writer's fence is checked ([scale.md — guarded write](../scale.md#guarded-write)). At the head the copy becomes `in_sync` and rejoins the live stream. A wiped volume whose log still starts at 1 is replayed from 1. Catch-up reads only `_repl_log`. It replaces the replay from the writer's in-memory entries.

#### Do not

- Let one copy connect to another.
- Run catch-up and live writes for one set on different queues.
- Snapshot a copy whose missing entries are still in the log.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Catch-up | Plain set, copies 2, `ack` 1. Stop :28732, write an entry, start :28732. The writer finds :28732 answering at N. Only `_repl_log` entries after N are read from :28731 and replayed. Copy `in_sync`. Green. |
| Batch | :28732 misses 1 200 entries. Catch-up uses three range reads of at most 500. |
| Wiped log kept | Remove :28732's volume while the log still starts at 1. The copies return by replay from 1, without a snapshot. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 2. snapshot

| | |
| --- | --- |
| **n** | 2 |
| **id** | `snapshot` |
| **dependsOn** | `catch-up` |
| **status** | pending |

#### Adds

Used when a copy is new, empty, or behind the oldest retained entry, and for a divergent copy of a set that is not a layout shard. A divergent shard copy is refilled instead (step [7](#7-shard-repair)).

1. On an in-sync source, read `L0 = applied_lsn` and its `applied_fence`.
2. `GET /export` from the source.
3. Recreate the target database empty, then `POST /import`.
4. Set the target's `_repl:state` to `applied_lsn = L0`, `applied_fence` from the source, and `fence` equal to the current writer's fence.
5. Catch up from `L0`.

Writes may continue during the export. Replaying after `L0` covers that tail, because each body is safe to apply twice. At most `REPL_MAX_BUILDS_PER_NODE` (2) snapshots run into one node at once. The rest wait.

#### Do not

- Import over a database that still has rows.
- Start a third snapshot into a node that already has two running.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Wiped trimmed | The test trims :28731's log with a range delete, so it no longer starts at 1 (retention is step [8](#8-retention)). Then it removes :28732's volume. The copies return by snapshot from :28731 plus catch-up, with the same `(applied_lsn, applied_fence)` and rows. |
| Fuzzy export | Writes continue during the export. After catch-up from `L0`, both copies have the same rows. |
| Build cap | Three snapshots into one node: never more than two at once. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 3. occupied-lsn

| | |
| --- | --- |
| **n** | 3 |
| **id** | `occupied-lsn` |
| **dependsOn** | `catch-up` |
| **status** | pending |

#### Adds

`Ok(lsn)` is returned only when `ack` copies have committed that entry. While a body has committed on fewer copies than `ack` and a resend can still succeed, that `lsn` stays occupied and the same entry is resent. A copy that already has it answers `already`. The caller does not submit a second body.

A copy refused the body when its transaction failed with anything other than a guard reply (`fenced`, `gap`, `divergent`), a transport error, or a resource error (disk full, memory, transaction size). A transport or resource error can be resent; that copy is `lagging`. Every copy checked the same `(prev, prev_fence)` and a body gives the same result on every copy, so when another copy committed the entry, the refusing copy does not hold the state its log claims ([scale.md — refused body](../scale.md#refused-body)). It becomes `refused`: no resend, no reads, no backoff loop. The copies that committed are kept, never restored to `prev`. The `lsn` stays occupied, and when the copies left cannot meet `ack` the call waits. Repair is step [6](#6-divergence) (step [7](#7-shard-repair) for a shard copy); until then a `refused` copy stays out and the set is yellow or red. When every copy refused the body, the body is bad: the head rolls back when this `lsn` is still the tip, and the caller receives the error. `lost` is not called. Tests make one copy refuse a body with the `fault` feature's "fail the body on one copy".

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
| **status** | pending |

#### Adds

When every copy rejected an entry and a newer `lsn` is already issued, commit an empty `_repl_log` row at the failed `lsn` with tag `hole`, then resend the successors. The head rolls back only when that `lsn` is still the tip and nobody committed it. `lost` ignores `hole`.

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
| **status** | pending |

#### Adds

On claim, read `_repl:state` from `copies − ack + 1` copies when `ack > 1`, otherwise from every reachable copy. With fewer answers than that, the set's writes wait. Store the new fence on each copy in that read before any data entry and before the reference is chosen:

```surql
UPDATE _repl:state SET fence = $fence WHERE applied_lsn = $seen AND fence < $fence;
```

Zero rows means the row moved, so read it again. Continue only when each of those copies has the new fence and `applied_lsn` is unchanged since the fence write.

On a set that is not a layout shard, the highest `(applied_lsn, applied_fence)` in that stable read set is the reference. Propagate its last entry to the other copies before any new `lsn`. A `lagging` copy is not the reference while enough others answer. A copy behind the reference is caught up from the reference's `_repl_log`.

On a layout shard, a copy that is only behind another copy is caught up from that copy's `_repl_log`. Every shard entry follows an acked commit, so the higher copy's history is valid. Divergent shard copies are step [7](#7-shard-repair).

Propagation and catch-up after the fence write send each entry with its own fence and check the new writer fence, so a copy that already stores the new fence accepts the entry.

#### Do not

- Append a data entry before the new fence is stored on the read set.
- Pick a lagging copy as the reference while enough others answer.
- Catch a divergent shard copy up from its other copy's `_repl_log` (step [7](#7-shard-repair)).

#### Test scenarios

| Name | Pass |
| --- | --- |
| Fence first | After claim and before the first data entry, every copy in the read set has `_repl:state.fence` equal to the new fence. An entry that still carries the old fence is refused `fenced` and does not advance `applied_lsn`. |
| Takeover | Plain set, copies 2, `ack` 1. Stop the writer after :28731 committed an entry and before :28732 did. A second process claims the lease, stores the new fence on both copies with `applied_lsn` unchanged, picks :28731 as reference, and fills :28732. :28732 accepts that old-fence entry under the new writer fence. No acked entry is missing. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 6. divergence

| | |
| --- | --- |
| **n** | 6 |
| **id** | `divergence` |
| **dependsOn** | `takeover`, `snapshot` |
| **status** | pending |

#### Adds

The common point is the highest `lsn` where the copy and the reference agree on `(lsn, fence)`. An entry that the read set can ack without stays on its copy, and that copy's next write fails the guard. A divergent copy of a set that is not a layout shard is snapshotted from the reference. On a commit set, the tags past the common point go to `lost(set, tags)` before the snapshot, skipping `hole`. A plain set is its own source of truth, so the owner is not called. The Venus `lost` hook and the three-copy re-run are [step 13](./plan.md#13-step-graph-copies).

A `refused` copy (step [3](#3-occupied-lsn)) is repaired in order ([scale.md — refused body](../scale.md#refused-body)). Version: a SurrealDB version that differs from a copy that committed makes it `failed`, with no rebuild. Schema: run `ensure` on every copy of the set and compare normalized `INFO FOR DB` with a committed copy; when `ensure` changed the refused copy, resend the entry once, and if it applies the copy catches up. Data: otherwise snapshot it from a copy that committed. `lost` is not called, because its log has no entry the reference lacks. A rebuilt copy that refuses the same entry again is `failed`, and the writer stops sending to it. A waiting call returns `Ok` once `ack` copies hold the entry.

#### Do not

- Catch the extra tail up onto the reference.
- Pass the tag `hole` to `lost`.
- Call the owner for a set that is not the commit set.
- Restore the copies that committed a body to repair a `refused` copy.
- Rebuild a `refused` copy whose SurrealDB version differs from the copies that committed.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Divergent | Plain set, copies 2, `ack` 2. Commit an entry on :28732 only, under the old fence (not acked). Pause :28732 and take over (read set and reference :28731). Write one entry; it waits for ack. Resume :28732. Its next write replies `divergent`. :28732 is rebuilt by snapshot from :28731, and the waiting write acks. The owner hook is not called. Repeated on a two-copy scratch commit set with a recording owner, `lost` receives the divergent entry's tag and never `hole`. |
| Rejected body | Plain set, copies 2, `ack` 2. :28732 fails the body once. :28732 is `refused`, then rebuilt by snapshot from :28731. The waiting call returns `Ok` at the same lsn. :28731's `applied_lsn` never goes back. `lost` is not called. |
| Schema drift | Redefine on :28732 a field the owner's schema defines with `OVERWRITE`, adding an `ASSERT` the next body breaks. :28732 is `refused`; `ensure` puts back the owner's definition, one resend applies, and :28732 is `in_sync`. No snapshot runs. |
| Rejected after rebuild | :28732 fails the body every time. After one rebuild it refuses again and is `failed`. Exactly one snapshot runs, and :28732 is sent nothing after that. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 7. shard-repair

| | |
| --- | --- |
| **n** | 7 |
| **id** | `shard-repair` |
| **dependsOn** | `takeover` |
| **status** | pending |

#### Adds

A search shard does not repair from another shard. A divergent shard copy is emptied and refilled from `_layout_item` and `_layout_commit`. Its other copy's `_repl_log` is not read. The writer continues from the copy that can still ack. A copy that is only behind is caught up (step [5](#5-takeover)), not refilled. A shard with no copy left is refilled from `_layout_item` by step 5's refill. The owner is not called.

On takeover, the new writer reads each shard's `_layout:cursor` and applies `_layout_commit` after it, in order. A delete is in that list. Step 5 of the plan already rebuilds the queue this way on start; this step makes it part of takeover. A commit set with no copy left calls `rebuild(set)`. What the Venus hook restores is [step 14](./plan.md#14-step-backup).

A `refused` shard copy is repaired the same way as in step [6](#6-divergence), except that its data step empties it and refills it from `_layout_item` and `_layout_commit`, never from its other copy. Shards ack on 1, so the write already returned; only the copy is repaired.

#### Do not

- Read another shard, or a divergent copy's other copy's `_repl_log`.
- Refill a shard copy that is only behind.
- Call the owner for a shard refill.
- Apply queued commits out of commit order.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Shard divergent | One copy of shard 1 commits an entry under the old fence, and the writer stops. Pause that copy's node, take over, write one commit, resume. The resumed copy replies `divergent`. It is emptied and refilled from `_layout_item` and `_layout_commit`, and ends with the same rows and cursor as its other copy. Neither its other copy's `_repl_log` nor shard 0 is read. The owner hook is not called. When both copies are reachable at takeover, the copy that is only behind is caught up from the other copy, and nothing is refilled. |
| Shard refused | The shard 1 copy on :28732 fails a body once. The write acks on :28731. The :28732 copy is `refused`, then emptied and refilled from the commit set, and ends with the same rows and cursor as :28731. Its other copy's `_repl_log` is not read, and :28731 is never rolled back. |
| Rebuild | Wipe every copy of a two-copy scratch commit set. A recording owner receives `rebuild(set)` once. No shard is read. |
| Queued takeover | Pause both search nodes, write two commits, stop the writer. A second process claims the lease. When the nodes resume, it applies both commits to every shard in order from its cursor. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 8. retention

| | |
| --- | --- |
| **n** | 8 |
| **id** | `retention` |
| **dependsOn** | `snapshot`, `shard-repair` |
| **status** | pending |

#### Adds

Delete `_repl_log` through the `lsn` every copy of that set has applied. Also delete anything past `REPL_LOG_RETAIN` (the newest 1M entries) or `REPL_LOG_RETAIN_SECS` (24 h), whichever limit is hit first. The writer runs retention for a set on claim, after a catch-up reaches the head, and every `REPL_CATCHUP_BATCH` entries written. Step 11's 30 s sweep also runs it. Tests call it directly.

A copy behind the oldest remaining entry returns by snapshot. Commit-set retention does not wait for shard cursors. A shard whose cursor is below the oldest retained commit entry is refilled from `_layout_item` into empty databases, then catches up from `L0`.

Until step 14 adds the archive, `venus-graph serve` does not trim graph commit sets. The scratch commit sets in the tests are trimmed. Graph archive before trim is [step 14](./plan.md#14-step-backup).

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

# Recover

Subplan of [step 10](./plan.md#10-step-recover). Eight steps, in order. A step starts when its `dependsOn` step is done. The accept rules are the scenarios under that step. Encode those scenarios as tests where the How line names a command. Do not add scenarios.

The writer is the only process that moves log entries. A copy never reads another copy. Live writes and catch-up for one set share that set's queue.

Fault injection is the plan's: `docker stop`, `docker start`, `docker pause`, volume removal, and the layer's `fault` cargo feature. Profile `graph` is up. Dev is one graph node (`:28730`) and two search nodes (`:28731`, `:28732`).

Later steps stay where they are. Step 11 starts catch-up when a node returns. Step 12 places a copy on another node. Step 13 runs the three-copy graph cases (quorum takeover, `lost` re-run, short of ack). Step 14 archives before trim and fills `rebuild` from backup.

## Summary

| # | id | Adds | Scenarios |
| --- | --- | --- | --- |
| [1](#1-catch-up) | `catch-up` | Replay `_repl_log` after a gap, `REPL_CATCHUP_BATCH` entries at a time, on the set's queue. | Catch-up, Batch, Wiped log kept |
| [2](#2-snapshot) | `snapshot` | Export and import, then catch up from `L0`. At most `REPL_MAX_BUILDS_PER_NODE` snapshots into one node. | Wiped trimmed, Fuzzy export, Build cap |
| [3](#3-occupied-lsn) | `occupied-lsn` | A body short of `ack` keeps its `lsn` until the resend lands, or the committed copies return to `prev`. | Occupied lsn |
| [4](#4-hole) | `hole` | An `lsn` nobody committed, sitting under a newer `lsn`, becomes an empty log row tagged `hole`. | Hole |
| [5](#5-takeover) | `takeover` | A new writer stores the fence before it chooses a reference or appends, then fills the other copy. | Fence first, Takeover |
| [6](#6-divergence) | `divergence` | A copy the reference does not contain is snapshotted from the reference. | Divergent |
| [7](#7-shard-repair) | `shard-repair` | An ahead or missing shard copy is refilled from the commit set. A new writer applies the queued commits in order. | Shard divergent, Rebuild, Queued takeover |
| [8](#8-retention) | `retention` | Trim what every copy has applied, and anything past `REPL_LOG_RETAIN`. A shard behind that log is refilled. | Retention, Retention cap, Refill after trim |

## Steps

### 1. catch-up

| | |
| --- | --- |
| **n** | 1 |
| **id** | `catch-up` |
| **dependsOn** | `step-project` |
| **status** | pending |

#### Adds

On `gap at N`, or on a `lagging` copy, read `_repl_log` after N from an in-sync copy of that set. Each range read takes at most `REPL_CATCHUP_BATCH` (500) entries. Replay each entry as a guarded write, in `lsn` order, on that set's queue. At the head the copy becomes `in_sync` and rejoins the live stream. A wiped volume whose log still starts at 1 is replayed from 1.

#### Do not

- Let one copy connect to another.
- Run catch-up and live writes for one set on different queues.
- Snapshot a copy whose missing entries are still in the log.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Catch-up | Stop :28732, project a new body for doc 0, start :28732. Its next entry gets `gap at N`. Only `_repl_log` entries after N are replayed from :28731. Copy `in_sync`. Green. |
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

Used when a copy is new, empty, behind the oldest retained entry, or divergent. Read `L0` and its fence from an in-sync source, `GET /export`, recreate the target database, `POST /import`, set `_repl:state` to `L0` and that fence, then catch up from `L0`. Writes may continue during the export. Replaying after `L0` covers that tail, because each body is safe to apply twice. At most `REPL_MAX_BUILDS_PER_NODE` (2) snapshots run into one node at once. The rest wait.

#### Do not

- Import over a database that still has rows.
- Start a third snapshot into a node that already has two running.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Wiped trimmed | Remove :28732's volume after the log is trimmed. The copies return by snapshot from :28731 plus catch-up, with the same `(applied_lsn, applied_fence)` and rows. |
| Fuzzy export | Writes continue during the export. After catch-up from `L0`, both copies have the same rows. |
| Build cap | Three snapshots into one node: never more than two at once. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 3. occupied-lsn

| | |
| --- | --- |
| **n** | 3 |
| **id** | `occupied-lsn` |
| **dependsOn** | `snapshot` |
| **status** | pending |

#### Adds

`Ok(lsn)` is returned only when `ack` copies have committed that entry. While a body has committed on fewer copies than `ack` and a resend can still succeed, that `lsn` stays occupied and the same entry is resent. A copy that already has it answers `already`. The caller does not submit a second body. When the other copies rejected the body itself, each copy that committed is restored to `prev` by the snapshot a divergent copy uses, the tip rolls back when this `lsn` is still the tip, and the caller receives the error. `lost` is not called.

#### Do not

- Allocate a new `lsn` while a body that committed on fewer copies than `ack` is still on a copy.
- Call `lost` for a body that never became history.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Occupied lsn | `ack` 2. One copy commits, the other rejects the body. The committed copy is restored to `prev`, the caller receives the error, and a retry is a single new log row. The rejected body is absent. A resendable miss (transport) keeps the same lsn until the second copy answers `already` or `ok`. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 4. hole

| | |
| --- | --- |
| **n** | 4 |
| **id** | `hole` |
| **dependsOn** | `occupied-lsn` |
| **status** | pending |

#### Adds

When every copy rejected an entry and a newer `lsn` is already issued, commit an empty `_repl_log` row at the failed `lsn` with tag `hole`, then resend the successors. `rollback_head` runs only when that `lsn` is still the tip and nobody committed it. `lost` ignores `hole`.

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

On claim, read `_repl:state` from `copies − ack + 1` copies when `ack > 1`, otherwise from every reachable copy. Fewer answers and that set's writes wait. Store the new fence on each copy in that read before any data entry and before the reference is chosen:

```surql
UPDATE _repl:state SET fence = $fence WHERE applied_lsn = $seen AND fence < $fence;
```

Zero rows means the row moved, so read it again. Continue only when each of those copies has the new fence and `applied_lsn` is unchanged since the fence write. On a graph set the highest `(applied_lsn, applied_fence)` in that stable majority is the reference. Propagate its last entry to the other copies before any new `lsn`. A `lagging` copy is not the reference while enough others answer. A copy behind the reference is caught up from its `_repl_log`.

#### Do not

- Append a data entry before the new fence is stored on the read set.
- Pick a lagging copy as the reference while enough others answer.
- Take a search shard's ahead copy as the source for its sibling (step [7](#7-shard-repair)).

#### Test scenarios

| Name | Pass |
| --- | --- |
| Fence first | After claim and before the first data entry, every copy in the read set has `_repl:state.fence` equal to the new fence. An entry that still carries the old fence is refused `fenced` and does not advance `applied_lsn`. |
| Takeover | Stop the writer after :28731 committed an entry and before :28732 did. A second process claims the lease, stores the new fence on the reachable copies with `applied_lsn` unchanged, picks :28731 as reference, and fills :28732. No acked entry is missing. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 6. divergence

| | |
| --- | --- |
| **n** | 6 |
| **id** | `divergence` |
| **dependsOn** | `takeover`, `snapshot` |
| **status** | pending |

#### Adds

The common point is the highest `lsn` where the copy and the reference agree on `(lsn, fence)`. An entry the majority can ack without stays on its copy. That copy's next write fails the guard. A divergent graph copy is snapshotted from the reference. On the commit set, tags past the common point go to `lost(set, tags)`, skipping `hole`. The three-copy re-run of those jobs is [step 13](./plan.md#13-step-graph-copies). This step's scenario is a set that is its own source of truth, so the owner hook is not called.

#### Do not

- Catch the extra tail up onto the reference.
- Pass the tag `hole` to `lost`.
- Call the owner for a set that is not the commit set.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Divergent | Commit an entry on :28732 only under the old fence. Pause :28732, take over (reference :28731), write one entry, resume :28732. Its next write replies `divergent`. The owner hook is not called. :28732 is rebuilt by snapshot from :28731. This set is its own source of truth, not a layout shard. |

- **How:** `cargo test -p surrealastic --test recover --features fault` and `cargo test -p venus-graph --test hooks`

### 7. shard-repair

| | |
| --- | --- |
| **n** | 7 |
| **id** | `shard-repair` |
| **dependsOn** | `takeover` |
| **status** | pending |

#### Adds

A search shard does not repair from a sibling. An ahead copy is emptied and refilled from `_layout_item` and `_layout_commit`. The writer continues from a copy that can still ack. A shard with no copy left is refilled from `_layout_item`. The owner is not called. On takeover the new writer reads each shard's `_layout:cursor` and applies `_layout_commit` after it, in order. A delete is in that list. A commit set with no copy left calls `rebuild(set)`. What that hook restores is [step 14](./plan.md#14-step-backup).

#### Do not

- Read the sibling shard's `_repl_log`.
- Call the owner for a shard refill.
- Apply queued commits out of commit order.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Shard divergent | One copy of shard 1 has an entry the other does not. Takeover continues from the copy that can still ack. The ahead copy is emptied and refilled from `_layout_item` and `_layout_commit`. Shard 0 is not read. The owner hook is not called. |
| Rebuild | Wipe both copies of shard 0. The layout refills it from `_layout_item` (`key % 2 = 0`). Shard 1 is not read. The owner hook is not called. |
| Queued takeover | Pause shard 1, write two commits, stop the writer. A second process claims the lease and applies both commits to shard 1 in order from its cursor. |

- **How:** `cargo test -p surrealastic --test recover --features fault` and `cargo test -p venus-graph --test hooks`

### 8. retention

| | |
| --- | --- |
| **n** | 8 |
| **id** | `retention` |
| **dependsOn** | `snapshot`, `shard-repair` |
| **status** | pending |

#### Adds

Delete `_repl_log` through the `lsn` every copy of that set has applied, and anything past `REPL_LOG_RETAIN` (24 h, or beyond the newest 1M entries), whichever limit is hit first. A copy behind the oldest remaining entry returns by snapshot. Commit-set retention does not wait for shard cursors. A shard whose cursor is below the oldest retained commit entry is refilled from `_layout_item` into empty databases, then catches up from `L0`. Graph archive before trim is [step 14](./plan.md#14-step-backup).

#### Do not

- Trim entries a reachable copy has not applied, unless they are past `REPL_LOG_RETAIN`.
- Replay a shard from commit `_repl_log` entry 1.
- Wait for a shard cursor before trimming the commit set.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Retention | After every copy applies 100 entries, they are deleted with one range delete. With :28732 down, entries it lacks stay until `REPL_LOG_RETAIN`. |
| Retention cap | With `REPL_LOG_RETAIN` set to 50 entries and :28732 down, the log keeps the newest 50; :28732 returns by snapshot. |
| Refill after trim | Stop both copies of shard 1, write and trim the commit set past shard 1's cursor, start them. Shard 1 is refilled from `_layout_item` into empty databases, then catches up; a doc deleted during the outage is gone, and no `_repl_log` read goes below `L0`. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

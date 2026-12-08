# Divergence

Subplan of [recover step 7](./recover.md#7-divergence). Five steps, in order. A step starts when its `dependsOn` step is done. The accept rules are the scenarios under that step. Encode those scenarios as tests where the How line names a command. Do not add scenarios.

The snapshot machine is [recover step 2](./recover.md#2-snapshot): build slot, read `L0`, export, recreate the target empty, import, set `_repl:state`, catch up from `L0`. Those three tests check the end (same rows, same log, at most two builds). They do not stop between the stages, and they rebuild a copy whose database was already removed. This subplan keeps that machine. It adds a stop at each stage, then uses those stops on the copies step 7 actually rebuilds: a divergent copy, and a `refused` copy whose rows are wrong.

A **common point** is the highest `lsn` at which the copy and the reference store the same `(lsn, fence)`. The **extra tail** is every entry on the copy after that point. A copy whose log is a prefix of the reference, with the same fence at every shared `lsn`, is only behind. It is caught up, not snapshotted.

Shard copies are not in these steps. A divergent or `refused` shard copy stays `failed` until [step 8](./recover.md#8-shard-repair) refills it from the commit set.

## Summary

Mark **status** here and on the step together. Steps 1 through 5 are done (2026-11-29).

| # | id | Status | Adds | Scenarios |
| --- | --- | --- | --- | --- |
| [1](#1-snapshot-stages) | `snapshot-stages` | done | Stop the existing snapshot after each stage, and check that stage on the trimmed-log rebuild. | L0 before export, Empty database, State is L0, Source too low, Catch-up from L0 |
| [2](#2-detect) | `detect` | done | Tell a prefix from an extra tail. Leave the extra tail off the reference. | Behind is catch-up, Common point, Divergent tip |
| [3](#3-plain-rebuild) | `plain-rebuild` | done | Snapshot a divergent copy of a set that is not a shard. Walk the stages while the extra row is still the thing being deleted. | Extra row gone, Divergent, Not a shard |
| [4](#4-commit-lost) | `commit-lost` | done | On a commit set, pass the extra tail's tags to `lost` before the database is removed. Skip `hole`. Amended 2026-12-06 (audit D16): the item ids of the tail as well. | Lost before remove, Hole skipped, Plain owner |
| [5](#5-refused) | `refused` | done | Repair a `refused` copy in order: version, schema, then one data snapshot. | Version mismatch, Schema drift, Schema already matches, Rejected body, Rejected after rebuild |

## Steps

### 1. snapshot-stages

| | |
| --- | --- |
| **n** | 1 |
| **id** | `snapshot-stages` |
| **dependsOn** | `snapshot` |
| **status** | done (2026-11-29) |

#### Adds

`LaneCopy::snapshot` already runs the six stages below. `hold_snapshots` stops only after stage 2. This step stops after every stage, under `fault`, so a test can read both copies before the next stage starts. The stops are `l0`, `export`, `empty`, and `state`. Releasing one runs the snapshot forward to the next stop, or to the end.

1. Take a build slot on the target node (`REPL_MAX_BUILDS_PER_NODE` stays 2).
2. **`l0`.** On the source, read `L0 = applied_lsn` and `applied_fence`. When `L0` is below the entry the copy needs, return before the target is touched.
3. **`export`.** `GET /export` from the source URL. The dump is in hand. The target database is unchanged.
4. **`empty`.** `DEFINE DATABASE` of a second database on the target node. No import yet. That database has no rows and no `_repl_log`. The live database is still the one readers use.
5. `POST /import` of that dump into the new database.
6. **`state`.** `UPSERT _repl:state` on the new database to `applied_lsn = L0`, `applied_fence` from stage 2, `fence` equal to the writer's fence. The import may have brought a later `_repl:state`; this write puts it back to the `L0` that was read. A fenced update of `repl_copy.database` then publishes the new database, and the previous one on that node is removed. Catch-up has not started.
7. Catch up from `L0`. The first range read is `L0 + 1`. A body the export already applied answers `already`.

The tests in this step use the trimmed-log rebuild from recover step 2 (the copy's database is already gone, the source log no longer starts at 1). They check the machine. The extra-row cases are step [3](#3-plain-rebuild), which uses the same stops.

#### Done

`LaneCopy::snapshot` stops at `l0`, `export`, `empty`, and `state` (`SnapshotStage`, `hold_snapshot_at`). `hold_snapshots(true)` is still the `l0` stop. A snapshot counts only after the source's real `L0` is at or above the entry the copy needs, so a source below that entry does not count and does not recreate the target. When the writer's remembered position is ahead of that real `L0`, catch-up tries the snapshot and then refuses it. After a snapshot, catch-up reads from `L0 + 1` through wherever the source has applied.

Tests in `tests/recover.rs`: `l0_before_export`, `empty_database`, `state_is_l0`, `source_too_low`, `catch_up_from_l0`. Fuzzy export and Build cap still pass on the `l0` stop.

#### Do not

- Import over a database that still has rows.
- Set the target's `applied_lsn` to whatever the import brought when that value differs from the `L0` read in stage 2.
- Read `_repl_log` below `L0` on the catch-up that follows.
- Recreate the target when the source's real `L0` is below the entry the copy needs.

#### Test scenarios

| Name | Pass |
| --- | --- |
| L0 before export | Hold at `l0` on a trimmed-log rebuild. Record the source's `applied_lsn` and `applied_fence`. The target has not been imported. Release to `export`: the dump exists, and those two numbers are the ones stage 6 will write. |
| Empty database | Hold at `empty`. The new database exists and has no user row and no `_repl_log`. The source still has its rows. The live copy has not been removed. Release, and the import then runs. |
| State is L0 | Hold at `l0`, then write more entries on the source, as Fuzzy export does. Hold at `state`. The target's `applied_lsn` and `applied_fence` are the pair recorded at `l0`, and `fence` is the writer's fence, while the source is already past that `L0`. Release. Both copies end at the same head, with the same rows and the same log. |
| Source too low | The writer's view of the source is ahead of the source's real `applied_lsn`, and that `applied_lsn` is below the entry the copy needs. The call fails before `REMOVE DATABASE`. The target's rows are unchanged. `snapshots` does not count a finished rebuild. |
| Catch-up from L0 | After `state`, the catch-up reads are only ranges at or above `L0 + 1`. No read starts at 1. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 2. detect

| | |
| --- | --- |
| **n** | 2 |
| **id** | `detect` |
| **dependsOn** | `snapshot-stages` |
| **status** | done (2026-11-29) |

#### Adds

On a set that is not a layout shard, compare the copy with the reference at claim and on a `divergent` reply.

The common point is the highest `lsn` through the shorter tip at which both `_repl_log` rows carry the same `fence`, found walking down from that tip: two logs that agree on `(lsn, fence)` agree below it, so rows retention already deleted do not matter (review M1). Logs that share rows but agree on none part just below the lowest shared `lsn`. Logs that share no row cannot be compared: the claim does not call either tail extra (the copy is caught up, or snapshotted past the log), and a `divergent` reply takes the reference's tip as the common point, so `lost` receives only what the copy holds above it. A copy with `applied_lsn` above the reference, or a different fence at a shared `lsn`, has an extra tail. That copy is `failed`: no live entries, no resend, not a catch-up source. The reference does not gain the extra tail, and its `applied_lsn` does not move back.

A copy that is only behind has no extra tail. It is caught up from the reference's `_repl_log`. No snapshot runs.

This step records the common point and quarantines the copy. It does not rebuild it. Amended 2026-12-06 (audit D8): a copy `failed` as `survivor`, one that holds acked entries a majority which read empty did not have, is quarantined the same way and is never rebuilt; the operator exports it first ([scale.md — writer takeover](../scale.md#writer-takeover); [audit C2](./scale-audit.md#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)). `a_divergent_tip_is_quarantined` already covers the quarantine; it stays, and the new tests add the common point and the prefix.

#### Done

On a set that is not a shard, the claim compares each read-set copy with the highest tip. A longer tip that disagrees on a shared fence is not the reference: it is `failed`, and the common point is stored on the copy. A shorter log with the same fences is caught up. A `divergent` reply on a plain set fails that copy the same way. A shard is unchanged.

Step 3 rebuilds that plain copy before the claim returns. `common_point` and `a_divergent_tip_is_quarantined` hold the snapshot to see the quarantine, then let the rebuild finish.

Tests in `tests/recover.rs`: `behind_is_catch_up`, `common_point`. `a_divergent_tip_is_quarantined` still passes.

#### Do not

- Append the extra tail onto the reference.
- Snapshot a copy that is only behind.
- Treat a different fence at the same `lsn` as a prefix.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Behind is catch-up | Plain set, copies 2, `ack` 1. :28732 is behind, and every shared `lsn` has the same fence. Catch-up replays the gap. `snapshots` stays 0. Both logs match. |
| Common point | The reference holds entries 1..=4. :28732 holds 1..=5, and the fence differs at lsn 4. Hold the snapshot. The common point is 3, :28732 is `failed`, and the reference's log stays 1..=4. Release. The copy is rebuilt and both logs are 1..=4. |
| Divergent tip | `a_divergent_tip_is_quarantined`: same lsn, different fence. Hold the snapshot. The claim has marked that copy `failed`, and the reference's log is unchanged. Release. The copy is rebuilt from the valid tip, and the next write lands on both. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 3. plain-rebuild

| | |
| --- | --- |
| **n** | 3 |
| **id** | `plain-rebuild` |
| **dependsOn** | `detect` |
| **status** | done (2026-11-29) |

#### Adds

A `failed` copy of a set that is not a layout shard, whose log has an extra tail, is rebuilt by the step [1](#1-snapshot-stages) snapshot. The source is the reference. The writer's fence is the one already stored on the read set.

The extra tail is still on the live database when the snapshot starts, and it stays there through the `empty` stop. The new database is empty at that stop. The `state` stop is after the switch: the copy now serves the reference's `L0`, and the previous database, extra row included, has been removed. After catch-up the copy is `in_sync`, the extra row is absent on both copies, and a write that was waiting on `ack` returns `Ok` at that same lsn.

A plain set does not call the owner. A layout shard is left `failed` and is not snapshotted.

#### Done

A plain copy with an extra tail is snapshotted from the reference, then caught up from that `L0`. The claim waits for that rebuild. A `divergent` reply does the same, and a write that was short of `ack` counts the rebuilt copy once it is `in_sync` at that lsn. `failed` becomes `in_sync` when the rebuild reaches the head. `refused` stays refused. A layout shard is not snapshotted. The owner is not called.

Tests in `tests/recover.rs`: `extra_row_gone`, `divergent_write_rebuilds`, `a_shard_is_not_snapshotted`. `common_point` and `a_divergent_tip_is_quarantined` hold the snapshot, then let this rebuild finish. `behind_is_catch_up` still runs no snapshot.

#### Do not

- Call `lost` or `rebuild` for a plain set.
- Snapshot a layout shard.
- Catch the extra tail up onto the reference.
- Move the reference's `applied_lsn` backwards.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Extra row gone | Plain set, copies 2, `ack` 2. :28732 holds a row and a log entry the reference does not. Hold at `empty`. The new database has neither, the live copy still has both, and the reference still has its own rows and the same `applied_lsn` it had at `l0`. Hold at `state`. :28732's `(applied_lsn, applied_fence)` is that `L0`, and `fence` is the writer's fence. Release. Both copies end with the same rows and the same log, and the extra row is on neither. |
| Divergent | Plain set, copies 2, `ack` 2. Commit an entry on :28732 only, under the old fence (not acked). Pause :28732 and take over (read set and reference :28731). Write one entry; it waits for ack. Resume :28732. Its next write replies `divergent`. :28732 is rebuilt by snapshot from :28731, and the waiting write acks. The owner hook is not called. :28731's `applied_lsn` never goes back. Exactly one snapshot runs. |
| Not a shard | One copy of a layout shard holds a different fence at the tip. Take over. That copy stays `failed`. `snapshots` stays 0. Its other copy is not emptied. Step 8 does the refill. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 4. commit-lost

| | |
| --- | --- |
| **n** | 4 |
| **id** | `commit-lost` |
| **dependsOn** | `plain-rebuild` |
| **status** | done (2026-11-29) |

#### Adds

On a commit set, while the extra tail is still on the live database, read the copy's `_repl_log` after the common point and call `lost(set, tags)`. Skip the tag `hole`. Then run the same snapshot as step [3](#3-plain-rebuild). The live database is removed only after the switch.

The call happens while the extra tail is still on the copy. A crash after `lost` and before the switch can call `lost` again with the same tags; the owner sees a repeat of tags it already has. A crash after the switch cannot read the tags, so the call is not delayed until after the import.

A plain set is its own source of truth. The owner is not called. The Venus `lost` hook and the three-copy re-run stay in [plan step 13](./plan.md#13-step-graph-copies). Here the owner is a recording owner on a scratch commit set.

#### Done

A commit-set rebuild reads the copy's `_repl_log` after the common point and calls `lost(set, tags)` after the export is in hand and before the live database is removed. The tag `hole` is left out. A later snapshot of the same tail calls `lost` again. A plain set does not call the owner.

Amended 2026-12-06 (audit D16): `lost` also receives the item ids of the discarded tail, read from `_layout_commit` on the divergent copy, and Venus merges them into `graph_jobs.dirty_doc_ids`, so under `serve` the lost docs are re-projected and not only the workspace re-queued. The rule is in [scale.md — divergence](../scale.md#divergence); the code change is [audit M22](./scale-audit.md#m22-lost-cannot-re-run-the-lost-docs-in-production). The tail is read as `id, tag` in key-range pages, never as the whole log with bodies ([audit H12](./scale-audit.md#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point)).

Tests in `tests/recover.rs`: `lost_before_remove`, `hole_skipped`. `divergent_write_rebuilds` is the plain-owner case: a recording owner, and `lost` is not called.

#### Do not

- Pass the tag `hole` to `lost`.
- Call the owner for a set that is not the commit set.
- Remove the database before `lost` has been called with the extra tail's tags.
- Include an entry at or below the common point in those tags.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Lost before remove | Scratch commit set, copies 2, `ack` 2, recording owner. :28732's extra tail is one entry with a tag. Hold at `export`. `lost` has been called once with that tag, and the entry is still on :28732. Release through the snapshot. Both copies match the reference, and that tag is not in the log. |
| Hole skipped | The extra tail is a `hole` and then one tagged entry. `lost` receives the tagged entry and never `hole`. |
| Plain owner | The plain-set case in [Divergent](#3-plain-rebuild) with a recording owner. `lost` is not called. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

### 5. refused

| | |
| --- | --- |
| **n** | 5 |
| **id** | `refused` |
| **dependsOn** | `commit-lost` |
| **status** | done (2026-11-29) |

#### Adds

A `refused` copy (recover step 3) has the same log as a copy that committed, and different rows or schema. Repair it cheapest first ([scale.md — refused body](../scale.md#refused-body)). `lost` is not called.

Both dev search nodes run one SurrealDB image, so the version case cannot be a real mismatch. The check reads a version string, and `fault` can substitute one node's string.

1. **Version.** Compare that string with a copy that committed. When they differ, the copy is `failed`. No `ensure`, no resend, no snapshot.
2. **Schema.** Run `ensure` on every copy of the set. Compare normalized `INFO FOR DB` on the refused copy with a copy that committed. When `ensure` changed the refused copy, resend the entry once. If it applies, catch the copy up. No snapshot.
3. **Data.** When the version matches and `ensure` changed nothing, snapshot from a copy that committed, through the step [1](#1-snapshot-stages) stops. The waiting call returns `Ok` once `ack` copies hold the entry. The copies that committed keep their `applied_lsn`.
4. **Again.** A copy that refuses the same entry after that snapshot is `failed`. The writer sends it nothing. A second snapshot does not start.

A layout shard is not snapshotted here. Step 8 refills it.

#### Done

A `refused` copy is repaired cheapest first. A substituted version string that differs from a copy that committed makes it `failed`, with no `ensure`, resend, or snapshot. When `ensure` changes the refused copy's schema (`INFO FOR DB` and `INFO FOR TABLE` for each table, which is where a field definition lives), the entry is resent once and the copy catches up. When that schema is unchanged, one snapshot runs from a copy that committed, then the same entry is sent once. A second refusal of that entry is `failed`, and nothing further is sent. `lost` is not called. A layout shard is left `refused`.

Tests in `tests/recover.rs`: `version_mismatch`, `schema_drift`, `schema_already_matches`, `rejected_body`, `rejected_after_rebuild`.

#### Do not

- Restore a copy that committed a body to `prev` because another copy refused it.
- Rebuild a `refused` copy whose version string differs from the copies that committed.
- Resend a refused body except the one resend after `ensure` changed that copy.
- Call `lost`. The refused copy's log has no entry the reference lacks.
- Snapshot a `refused` copy whose schema `ensure` just repaired.
- Run a second snapshot after the rebuilt copy refuses the same entry again.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Version mismatch | Plain set, copies 2, `ack` 2. :28732 fails the body once and is `refused`. Its version string differs from :28731. It becomes `failed`. `snapshots` stays 0, and it is sent nothing further. :28731's `applied_lsn` does not go back. The call is still waiting. |
| Schema drift | The owner's `schema` defines a field with `OVERWRITE`. On :28732, redefine that field with an `ASSERT` the next body breaks. :28732 is `refused`. `ensure` puts the owner's definition back, one resend applies, and :28732 is `in_sync`. No snapshot runs. |
| Schema already matches | :28732 fails the body once, and `INFO FOR DB` already matches the copy that committed. `ensure` changes nothing, so there is no resend. Hold at `empty`: :28732's rows are gone, :28731's are not. Hold at `state`: :28732 is at the committed copy's `L0`. Release. The waiting call returns `Ok` at the same lsn. `lost` is not called. |
| Rejected body | Plain set, copies 2, `ack` 2. :28732 fails the body once. :28732 is `refused`, then rebuilt by snapshot from :28731. The waiting call returns `Ok` at the same lsn. :28731's `applied_lsn` never goes back. `lost` is not called. |
| Rejected after rebuild | :28732 fails the body every time. After one rebuild it refuses the same entry again and is `failed`. Exactly one snapshot runs, and :28732 is sent nothing after that. |

- **How:** `cargo test -p surrealastic --test recover --features fault`

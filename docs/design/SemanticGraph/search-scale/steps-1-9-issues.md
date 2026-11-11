# Steps 1–9 review

This review checks the code behind board steps 1–9 against [plan.md](./plan.md) and [scale.md](../scale.md) (2026-11-10). It covers `crates/surrealastic` (writer, layout, router, link) and `crates/venus-graph` (project, jobs, query, migrate).

Each Pass row in steps 1–9 has a test that asserts it, and `cargo test -p venus-graph --test recon` passes. The issues below are in code those tests do not reach, or in rules from the plan's Do-not lists that the code breaks. Several of them break invariants that [recover.md](./recover.md) relies on, so they need fixing before step 10 starts. The [fix order](#fix-order) says which ones.

| Severity | Issue | Status | Where it shows |
| --- | --- | --- | --- |
| High | [1. A live write can overtake queued commits](#1-a-live-write-can-overtake-queued-commits) | Done | A write drains the shard's queue before it applies |
| High | [2. A doc that loses a heading keeps its old rows](#2-a-doc-that-loses-a-heading-keeps-its-old-rows) | Open | A removed heading stays on the graph and on the shard |
| High | [3. Catch-up sends bypass the copy's lane](#3-catch-up-sends-bypass-the-copys-lane) | Open | Two entries in flight to one copy; catch-up runs off the set's queue |
| Medium | [4. The write path dials and reconnects](#4-the-write-path-dials-and-reconnects) | Open | Each shard apply may drop the socket and open a new one |
| Medium | [5. Item and commit tables are read by offset](#5-item-and-commit-tables-are-read-by-offset) | Open | Refill and queue rebuild read whole tables, with rows skipped or read twice |
| Medium | [6. Concurrent writes on one layout interleave](#6-concurrent-writes-on-one-layout-interleave) | Open | Fan-out order can differ from commit order |
| Medium | [7. A copy that rejected a body is retried forever](#7-a-copy-that-rejected-a-body-is-retried-forever) | Open | The probe replays the same failing entry every tick |
| Low | [8. `Layout::open` writes DDL before it holds the lease](#8-layoutopen-writes-ddl-before-it-holds-the-lease) | Open | A process that loses the claim has already written schema |
| Low | [9. `migrate_surreal` writes DDL outside the hook](#9-migrate_surreal-writes-ddl-outside-the-hook) | Open | A stray `⟨WORKSPACE_ID⟩` database on every node |
| Low | [10. Smaller deviations](#10-smaller-deviations) | Open | Test-only read paths, `exact` scan, root container user |
| Low | [11. Test coverage gaps](#11-test-coverage-gaps) | Open | Code paths in steps 5 and 6 that no test exercises |
| Low | [12. Stale plan text](#12-stale-plan-text) | Open | Step 3 and recover.md step 1 describe the code inaccurately |

## 1. A live write can overtake queued commits

**Severity:** High

`Inner::fan_out` ([layout.rs](../../../../crates/surrealastic/src/layout.rs), `fan_out`) writes a new commit to a shard straight away whenever that shard has an in-sync copy. It does not check whether `queue` still holds earlier commits for the shard. The probe loop marks a copy `in_sync` again (`recover_copy` → `writer.revive`) up to 200 ms before the pump drains that shard's queue. When a `Layout::write` arrives in that gap, commit n+1 reaches the shard first and the pump writes commit n after it.

```mermaid
sequenceDiagram
    participant Probe
    participant Write as Layout::write
    participant Pump
    participant Shard
    Note over Shard: commit n queued
    Probe->>Shard: revive, in_sync
    Write->>Shard: commit n+1, cursor = n+1
    Pump->>Shard: commit n, cursor = n
    Note over Shard: key in both commits holds n's body
```

The shard's `_layout:cursor` moves backwards, and any key both commits touched keeps the older body. The "Queue order" test passes because no write happens while the copy is being revived.

**Fix.** In `fan_out`, if the shard's `queue` is not empty, append the new commit to it and do not apply it directly. Hold `queue`'s lock while making that check and the push, so the pump cannot drain in between. Add a scenario to step 5: "Queue order under revive: pause shard 1, write a commit, resume, write a second commit while the first is still queued; the cursor ends at the second commit and the row holds the second body."

**Status:** Fixed (2026-11-11). Appending alone would leave a busy shard draining one commit per 200 ms pump tick, so the write drains instead: `fan_out` calls `apply_in_order`, which applies the shard's queued commits oldest first through `drain_queue`, then the new commit. If any of them fails, the new commit is queued behind the rest. The pump uses the same `drain_queue`. Both run under the `apply` lock, so they cannot interleave. Step 5 gained the scenario "Queue order under revive" (`queue_order_under_revive` in `tests/layout_live.rs`). It holds the pump through a `fault`-only hook, so `layout_live` now requires `--features fault`. The test failed on the old code (`n28731 kept the older body: [{ n: 100 }]`) and passes on the fix. All surrealastic suites and the venus-graph `project`, `query`, and `enqueue` suites pass.

## 2. A doc that loses a heading keeps its old rows

**Severity:** High

`project` ([project.rs](../../../../crates/venus-graph/src/project.rs)) deletes only the heading and `contains` ids in the doc's *current* version. The search item body works the same way. The layout's `push_item` replaces `_layout_item.rids` but never deletes the ids it held before. When a doc goes from `h1, h2` to just `h1`, the graph and the shard both keep `heading:[doc, 'h2']`, and `@@` keeps returning it. Hydrate finds the row on the graph too, so the hit is not dropped.

scale.md says Venus graph writes replace one doc's rows, and the body rule forbids a field scan. The fixtures only ever shrink through `remove`, so no test catches this.

**Fix.** The previous id list has to come from data that is already keyed:
- **Shard.** In `push_item`, read the existing `_layout_item:{key}.rids` inside the commit transaction and carry it in the `_layout_commit` items list as `prev_rids`. `shard_body` deletes `prev_rids − rids` before applying the body.
- **Graph.** `project` deletes the same `prev_rids − rids` difference in the commit body. Do this in the same guarded transaction, with a `LET` on `_layout_item:{key}`, so the read and the deletes see one consistent state.

Add a scenario to step 6: "Shrinking doc: project doc 0 with `h1, h2`, then with `h1` only; `heading:[doc0, 'h2']` is gone on the graph and on both shard copies."

## 3. Catch-up sends bypass the copy's lane

**Severity:** High

`Inner::replay_copy` ([layout.rs](../../../../crates/surrealastic/src/layout.rs)) runs in the probe task and calls `link::apply` directly. That skips the copy's lane in `writer.rs` and the layout's `apply` lock. Two step 4 and step 5 Do-nots are broken as a result:
- more than one entry can be in flight to a copy at once;
- catch-up and live writes for one set run on different queues.

The bodies are idempotent, so the extra send gets `already` or `gap` and no data is corrupted. But [recover.md](./recover.md) step 1 assumes catch-up runs on the set's queue. The step 4 "One in flight" test cannot see this, because `peak_in_flight` counts only lane sends.

**Fix.** Send replay entries through the writer's lane for that copy. Hold the set's queue while a catch-up batch runs, so a live entry for that copy waits behind it. This is recover.md step 1's work; do it there rather than patching it first.

## 4. The write path dials and reconnects

**Severity:** Medium

Before every shard apply, `fan_out` and `apply_queued` call `note_health(set, false)`. For an `in_sync` copy whose in-memory `applied` is still below `head`, that path calls `recover_copy`. This happens after every ack-1 write until `settle_late` records the slower copy's reply. `recover_copy` runs `cluster.disconnect(node)`, opens a new WebSocket, signs in, and reads `_repl:state`. The code's own comment says the write path does not dial. Under steady writes the expected cost is one reconnect per shard per write. The `refill_log_starts_after_l0` source grep only checks that the `probe` flag is false, so it does not notice.

**Fix.** On the write path (`probe == false`), only take `known == Some(false)` into account. Never call `recover_copy` from it. Keep `recover_copy` on the probe timer. When recover.md step 1 lands, drive catch-up from `gap at N` replies and from the probe, not from the write path.

## 5. Item and commit tables are read by offset

**Severity:** Medium

`read_item_table` and `read_commits` page with `ORDER BY id LIMIT n START offset`. `read_commits` also walks the whole `_layout_commit` table and filters `from..=to` in Rust. scale.md calls for range reads by key: `_layout_item:$from..` and `_layout_commit:$from..=$to`.
- Cost grows with the square of the table size. `rebuild_queue` runs on every `Layout::open`.
- Offset paging while commits are being written can skip a row or return it twice.

**Fix.** Page `_layout_item` by key with `_layout_item:$after.. LIMIT $batch`, and take the next `$after` from the last id returned. Read `_layout_commit:$from..=$to` in `REPL_CATCHUP_BATCH` slices. Extend the source check in `tests/layout.rs` so it fails on `START` in `layout.rs`.

## 6. Concurrent writes on one layout interleave

**Severity:** Medium

`Layout::write` takes the `apply` lock only after its commit entry has acked. When two calls overlap, commit A can get lsn n and B lsn n+1, while B takes `apply` first and fans out before A. The effect on the shard is the same as issue 1. Venus currently runs one job at a time per wiki, so this cannot happen yet. Nothing in the API enforces that, though.

**Fix.** Hold one per-layout write lock across the commit and its fan-out, or have fan-out wait until every lower commit has been fanned out (a ticket per commit lsn). The lock is simpler and matches the one-job-at-a-time model.

## 7. A copy that rejected a body is retried forever

**Severity:** Medium

A hard body error, meaning neither a guard reply nor a transport error, marks the copy `lagging`. On each probe tick, `replay_copy` sends the same entry again, it fails again, `probes` is set to `false` and the socket is dropped, and the next tick dials again. The loop never ends and makes no progress. recover.md step 3 (occupied lsn) is the intended fix. Until then, this is a hot loop that keeps reconnecting.

**Fix.** Implement it as recover.md step 3: restore the copies that committed the entry back to `prev`, roll the head back, and return the error to the caller. Until then, give `replay_copy` a backoff after a non-guard error.

## 8. `Layout::open` writes DDL before it holds the lease

**Severity:** Low

`Layout::open` runs `ensure_schema` on every copy before `cluster.claim`. A second `serve` that loses the claim has therefore already run `ensure` and the owner's schema on every copy. The statements are idempotent, but a process without the lease is writing to replicated databases.

**Fix.** Claim first, then run `ensure_schema`. The step 6 "Serve" test already checks that the losing process writes no log entry. Extend it to check that it ran no DDL, for example with a schema statement that records which holder wrote it.

## 9. `migrate_surreal` writes DDL outside the hook

**Severity:** Low

`migrate_surreal` ([migrate.rs](../../../../crates/venus-graph/src/migrate.rs)) is left over from step 3. It connects to each node and defines the graph or search schema in database `⟨WORKSPACE_ID⟩`. That is not a shard database or a commit set database. `serve` no longer calls it, but step 3's tests still do. It leaves a stray database on each node and is the one place Venus writes DDL outside the `schema` hook.

**Fix.** Move step 3's "Graph has no index" and "Search has no graph" tests onto the databases `ensure` creates (`graph_database(ws)`, `shard_database(ws, epoch, shard)`), the same way step 6's "Schema hook" does. Then delete `migrate_surreal`.

## 10. Smaller deviations

**Severity:** Low

| Item | Where | Fix |
| --- | --- | --- |
| `Cluster::read` and `Layout::read` load the map from Postgres on every call, and `read_shard` runs a 400 ms TCP probe per copy per read. Only tests use them; the router is correct. | `cluster.rs`, `layout.rs` | Mark them test-only, or route them through `Router`. |
| `Cluster::read` decides `behind` by searching the reply text for the word `behind`. | `cluster.rs` | Classify the thrown error, as `router.rs` does. |
| `search()` needs a `&Layout` for the `lagging` flag, so a `serve` that does not hold the lease cannot answer `@@`. | `query.rs` | Make `layout` optional and leave `lagging` unknown without it. |
| `exact()` filters on `mention.norm` with no index on the graph, so it scans the table. | `query.rs`, `schema.rs` | Add a plain (not `SEARCH`) index on `mention.norm` to the graph schema. |
| The SurrealDB containers run as `user: "0:0"`, because the image user cannot write to a new named volume. | `docker-compose.yml` | Add an init step that sets the owner of `/data`, then run as 65532. |

## 11. Test coverage gaps

**Severity:** Low

| Step | Gap |
| --- | --- |
| 4 | "One in flight" counts only lane sends, so replay sends (issue 3) are not counted. |
| 5 | "Empty shard" writes nothing after the wipe, so `refill`'s "then apply commits after `L0`" branch is never run. Add a write between the wipe and the refill. |
| 5 | No scenario covers a write while a queued shard is being revived (issue 1). |
| 6 | "Graph not acked" does not check that the job stays pending: the test has no `graph_jobs` row. |
| 6 | "New wiki" calls `ensure_wiki(…, 1, 1)` directly, so `serve()`'s `shard_count = 1` default is not what the test exercises. |
| 6 | No scenario re-projects a doc with fewer headings (issue 2). |

## 12. Stale plan text

**Severity:** Low

- [plan.md](./plan.md) step 3, "Allocation", still describes four `search_allocation` rows. The test checks `layout_db` and `repl_copy`, which is correct since step 6. Update the Work and Pass text to match.
- [recover.md](./recover.md) step 1 says the writer adds a re-check of lagging copies. `Layout` already has one: the probe loop plus `fetch_log`. Reword step 1 to say it moves that work onto the set's queue (issue 3) and removes the in-memory `remembered` log.

## Fix order

1. **Issue 1.** Queue before apply, plus its step 5 scenario. This is a correctness bug in shipped code, and the fix is small.
2. **Issue 2.** `prev_rids` deletes, plus its step 6 scenario. This is a correctness bug in the Venus path that runs today.
3. **Issue 6.** A per-layout write lock. It is a one-line guard, and it closes the same ordering hole as issue 1 from the other direction.
4. **Issue 4.** No dialing on the write path. It is independent of the others, and step 10's catch-up tests would be noisy without it.
5. **Issue 5.** Range reads for `_layout_item` and `_layout_commit`. recover.md steps 7 and 8 (refill after trim, queue rebuild on takeover) build on these readers.
6. **Step 10 prerequisite: the two-fence guard** ([scale.md — guarded write](../scale.md#guarded-write)). Change `guard.rs` and `link::apply`, and keep the step 4 `live` tests passing.
7. **Issue 3**, as recover.md step 1. Catch-up moves onto the lane and the set's queue.
8. **Issue 7**, as recover.md step 3 (occupied lsn).
9. **Issues 8, 9, 10, 11, 12.** These are cleanup and can be done in any order alongside step 10. Do issue 12's plan text before recover.md step 1 starts.

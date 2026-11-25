# Steps 1–9 review

This review checks the code behind board steps 1–9 against [plan.md](./plan.md) and [scale.md](../scale.md) (2026-11-10). It covers `crates/surrealastic` (writer, layout, router, link) and `crates/venus-graph` (project, jobs, query, migrate).

Each Pass row in steps 1–9 has a test that asserts it, and `cargo test -p venus-graph --test recon` passes. The issues below are in code those tests do not reach, or in rules from the plan's Do-not lists that the code breaks. Several of them break invariants that [recover.md](./recover.md) relies on, so they need fixing before step 10 starts. The [fix order](#fix-order) says which ones.

| Severity | Issue | Status | Where it shows |
| --- | --- | --- | --- |
| High | [1. A live write can overtake queued commits](#1-a-live-write-can-overtake-queued-commits) | Done | A write drains the shard's queue before it applies |
| High | [2. A doc that loses a heading keeps its old rows](#2-a-doc-that-loses-a-heading-keeps-its-old-rows) | Done | Old headings are deleted on the graph by traversal and on each shard from `_layout_rids` |
| High | [3. Catch-up sends bypass the copy's lane](#3-catch-up-sends-bypass-the-copys-lane) | Done | Catch-up is a job on the copy's lane (recover.md step 1) |
| Medium | [4. The write path dials and reconnects](#4-the-write-path-dials-and-reconnects) | Done | The write path reads only memory; recovery runs on the probe |
| Medium | [5. Item and commit tables are read by offset](#5-item-and-commit-tables-are-read-by-offset) | Done | Both tables are read by key range |
| Medium | [6. Concurrent writes on one layout interleave](#6-concurrent-writes-on-one-layout-interleave) | Open | Fan-out order can differ from commit order |
| Medium | [7. A copy that rejected a body is retried forever](#7-a-copy-that-rejected-a-body-is-retried-forever) | Done | The copy is `refused` and not retried (recover.md step 3); repair is steps 6 and 7 |
| Low | [8. `Layout::open` writes DDL before it holds the lease](#8-layoutopen-writes-ddl-before-it-holds-the-lease) | Done | The lease is claimed before `ensure` |
| Low | [9. `migrate_surreal` writes DDL outside the hook](#9-migrate_surreal-writes-ddl-outside-the-hook) | Done | Removed; step 3 tests check the databases the layout creates |
| Low | [10. Smaller deviations](#10-smaller-deviations) | Done | Reads stay in memory, `search` needs no lease, `norm` is indexed, nodes run as 65532 |
| Low | [11. Test coverage gaps](#11-test-coverage-gaps) | Done | Every listed gap has a test; one fails until issue 3 |
| Low | [12. Stale plan text](#12-stale-plan-text) | Done | Step 3 describes `layout_db` and `repl_copy`; recover.md step 1 starts from the existing probe and `fetch_log` |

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

**Status:** Fixed (2026-11-11). The mechanism differs from the proposal above. A live write's fan-out uses the caller's items in memory and never sees what the commit transaction computed, so `prev_rids` stored in `_layout_commit` would have needed a read back from the commit set.

- **Shard.** Each shard keeps `_layout_rids:{key}`, the rids it last wrote for that item. `shard_body` reads that row inside the shard's guarded entry, deletes `old − new` (`old ∪ new` for a delete), then writes the body and the new list. Live apply, queued apply, refill, and replay all go through `shard_body`, and the lookup is keyed on the shard's own data.
- **Graph.** `project` deletes the page's previous headings, their mentions, and the `contains` and `mentions` edges by traversal from `page:{doc}` before it rewrites the doc. Each delete is one statement, so a commit body split across entries stays valid.

Fixing this exposed a latent bug in `Body::append`. It renamed parameters one key at a time, so when the target already held fewer parameters than the appended body, renames chained (`$p0 → $p1`, then that `$p1 → $p2`) and a statement read `NONE`. `append` and `extract_statement` now rename every `$name` in a single pass (`rename_params`), and the unit test `append_does_not_chain_renames` covers it. Step 6 gained "Shrinking doc" (`shrinking_doc` in `tests/project.rs`). All surrealastic suites and the venus-graph `project`, `query`, `enqueue`, and `schema` suites pass.

## 3. Catch-up sends bypass the copy's lane

**Severity:** High

`Inner::replay_copy` ([layout.rs](../../../../crates/surrealastic/src/layout.rs)) runs in the probe task and calls `link::apply` directly. That skips the copy's lane in `writer.rs` and the layout's `apply` lock. Two step 4 and step 5 Do-nots are broken as a result:
- more than one entry can be in flight to a copy at once;
- catch-up and live writes for one set run on different queues.

The bodies are idempotent, so the extra send gets `already` or `gap` and no data is corrupted. But [recover.md](./recover.md) step 1 assumes catch-up runs on the set's queue. The step 4 "One in flight" test cannot see this, because `peak_in_flight` counts only lane sends.

**Fix.** Send replay entries through the writer's lane for that copy. Hold the set's queue while a catch-up batch runs, so a live entry for that copy waits behind it. This is recover.md step 1's work; do it there rather than patching it first.

**Status:** Fixed (2026-11-11) by [recover.md step 1](./recover.md#1-catch-up). Catch-up is a job on the copy's lane, which runs one job at a time, and live entries issued after it queue behind it. `one_in_flight_with_catch_up` (peak in flight per copy, live and catch-up counted together) passes with its `#[ignore]` removed.

## 4. The write path dials and reconnects

**Severity:** Medium

Before every shard apply, `fan_out` and `apply_queued` call `note_health(set, false)`. For an `in_sync` copy whose in-memory `applied` is still below `head`, that path calls `recover_copy`. This happens after every ack-1 write until `settle_late` records the slower copy's reply. `recover_copy` runs `cluster.disconnect(node)`, opens a new WebSocket, signs in, and reads `_repl:state`. The code's own comment says the write path does not dial. Under steady writes the expected cost is one reconnect per shard per write. The `refill_log_starts_after_l0` source grep only checks that the `probe` flag is false, so it does not notice.

**Fix.** On the write path (`probe == false`), only take `known == Some(false)` into account. Never call `recover_copy` from it. Keep `recover_copy` on the probe timer. When recover.md step 1 lands, drive catch-up from `gap at N` replies and from the probe, not from the write path.

**Status:** Fixed (2026-11-11). The cost was worse than reconnect churn. Locally the slower copy's reply usually lands before the next write, so a healthy pair hid the bug. But when a copy stops answering, it is still `in_sync` with a lower position, and the next write called `recover_copy`, which dialed the paused node inside the write and waited out its 8 s timeout. One slow copy stalled every ack-1 write. `note_health(set, false)` now reads only the writer's memory (`writer.copy_nodes`, no `repl_copy` query): a copy the last probe found down is marked `lagging`, and nothing else happens. The probe path keeps `recover_copy`. Step 5 gained "Write path does not dial" (`write_path_does_not_dial` in `tests/layout_live.rs`), counting WebSocket dials through a `fault`-only `Cluster::dials()`. On the old code it failed with `write 1 waited on the paused copy: 8.01s`; with the fix it passes. All surrealastic suites and the venus-graph `project`, `query`, `enqueue`, and `schema` suites pass.

## 5. Item and commit tables are read by offset

**Severity:** Medium

`read_item_table` and `read_commits` page with `ORDER BY id LIMIT n START offset`. `read_commits` also walks the whole `_layout_commit` table and filters `from..=to` in Rust. scale.md calls for range reads by key: `_layout_item:$from..` and `_layout_commit:$from..=$to`.
- Cost grows with the square of the table size. `rebuild_queue` runs on every `Layout::open`.
- Offset paging while commits are being written can skip a row or return it twice.

**Fix.** Page `_layout_item` by key with `_layout_item:$after.. LIMIT $batch`, and take the next `$after` from the last id returned. Read `_layout_commit:$from..=$to` in `REPL_CATCHUP_BATCH` slices. Extend the source check in `tests/layout.rs` so it fails on `START` in `layout.rs`.

**Status:** Fixed (2026-11-11). Implemented as proposed.

- `read_item_table` reads `_layout_item:..` (first page), then `_layout_item:{last + 1}..`, `LIMIT REPL_CATCHUP_BATCH`. Ids are integers, so an inclusive start one past the last key is exact.
- `read_commits` reads `_layout_commit:{from}..={to}` in slices of `REPL_CATCHUP_BATCH` lsns. It no longer walks the whole table and filters in Rust.

Both were checked on SurrealDB 2.7 first: rows come back in key order, negative keys page correctly, and `EXPLAIN` shows `Iterate Range`. `tests/layout.rs` gained `layout_tables_read_by_key_range`, which fails on `START` or a whole-table `FROM _layout_item` / `FROM _layout_commit` in `layout.rs`. Step 5 gained "Paged reads" (`paged_reads` in `tests/layout_live.rs`), which sets the batch to 2 so both readers cross several page boundaries. All surrealastic suites and the venus-graph `project`, `query`, `enqueue`, and `schema` suites pass.

## 6. Concurrent writes on one layout interleave

**Severity:** Medium

`Layout::write` takes the `apply` lock only after its commit entry has acked. When two calls overlap, commit A can get lsn n and B lsn n+1, while B takes `apply` first and fans out before A. The effect on the shard is the same as issue 1. Venus currently runs one job at a time per wiki, so this cannot happen yet. Nothing in the API enforces that, though.

**Fix.** Hold one per-layout write lock across the commit and its fan-out, or have fan-out wait until every lower commit has been fanned out (a ticket per commit lsn). The lock is simpler and matches the one-job-at-a-time model.

## 7. A copy that rejected a body is retried forever

**Severity:** Medium

A hard body error, meaning neither a guard reply nor a transport error, marks the copy `lagging`. On each probe tick, `replay_copy` sends the same entry again, it fails again, `probes` is set to `false` and the socket is dropped, and the next tick dials again. The loop never ends and makes no progress. Until it is fixed, this is a hot loop that keeps reconnecting.

**Fix.** ~~Implement it as recover.md step 3: restore the copies that committed the entry back to `prev`, roll the head back, and return the error to the caller.~~ Until the real fix lands, give `replay_copy` a backoff after a non-guard error.

**Revised fix (2026-11-11).** Rolling back the copies that committed was the wrong direction. Every copy checks the same `(prev, prev_fence)`, and the body rule makes a body give the same result on every copy. So when copy A commits an entry and copy B refuses it, the entry is sound and B does not hold the state its log claims. Restoring A would punish the copy that matches the log, keep B broken, and fail the caller's write for no reason. The causes are B's schema or data drifting, a different SurrealDB version, or a resource error (which is not a refusal).

- **recover.md step 3.** B becomes `refused`: no resend, no reads, no backoff loop. The copies that committed are kept. The lsn stays occupied, and a call that cannot meet `ack` without B waits. A body every copy refuses is still the caller's error.
- **recover.md steps 6 and 7.** B is repaired, cheapest check first: a different SurrealDB version makes it `failed` with no rebuild; otherwise `ensure` runs and the entry is resent once; otherwise B is rebuilt (snapshot from a committed copy, or refill from the commit set for a shard). A rebuilt copy that refuses again is `failed`.
- **scale.md.** "When a write does not reach ack" and "Restore, case by case" describe this, a new section [Refused body](../scale.md#refused-body) holds the repair order, and `repl_copy.state` gains `refused` and `failed`.

No code changes now: the restore was never built. Today's code marks B `lagging` and the backoff limits the retries, which is an acceptable placeholder until steps 3, 6, and 7. After them, the backoff stays only for resource errors.

**Status (2026-11-12):** Done by [recover.md step 3](./recover.md#3-occupied-lsn). A copy that rejects a body another copy committed is `refused`: no resend, no catch-up, no backoff loop. The committed copies keep the entry. Its repair (version, schema, rebuild) is recover.md steps 6 and 7. The test `rejected_body_backs_off` became `refused_shard_copy_is_left_alone`. The interim fix below (2026-11-11) is kept for history.

**Interim fix (2026-11-11).** The backoff is in; the restore stays with recover.md step 3, which needs snapshot (recover.md step 2).

- **Backoff.** Each `(set, node)` has a failure count and a retry time. A recovery that fails while the node still answers its probe waits the probe interval, doubled on each failure in a row, at most 60 s (`RECOVER_BACKOFF_MAX`). This covers a refused body and a replay that stops on a `gap` or `divergent` reply, which looped the same way. Success clears the backoff.
- **Socket.** A refused body no longer drops the connection; only transport errors do.
- **Explicit catch-up.** `Layout::catch_up` tries at once, ignoring the backoff. Test helpers and step 11's monitor ("node is up, catch up its copies") need that.

Step 5 gained "Rejected body backs off" (`rejected_body_backs_off` in `tests/layout_live.rs`), with a `fault`-only `Layout::rejected_replays()` counter. On the old code it failed with 8 retries in 3 s at a 200 ms probe; with the fix it passes. A unit test, `recovery_backoff_doubles_and_caps`, pins the delays.

The extra pause in `layout_live` made a harness race in `tests/live.rs` show up in most full runs: `compose up --wait` fails at once on a container still reported `unhealthy` after an unpause. `live.rs` now retries that step (`search_up`), as the venus-graph tests already did. Two full surrealastic runs and the venus-graph `project`, `query` (run twice), `enqueue`, and `schema` suites pass.

## 8. `Layout::open` writes DDL before it holds the lease

**Severity:** Low

`Layout::open` runs `ensure_schema` on every copy before `cluster.claim`. A second `serve` that loses the claim has therefore already run `ensure` and the owner's schema on every copy. The statements are idempotent, but a process without the lease is writing to replicated databases.

**Fix.** Claim first, then run `ensure_schema`. The step 6 "Serve" test already checks that the losing process writes no log entry. Extend it to check that it ran no DDL, for example with a schema statement that records which holder wrote it.

**Status:** Fixed (2026-11-11). `Layout::open` claims the commit set's lease, then runs `ensure_schema`. The writer reads each copy's position before `ensure`; a database that does not exist yet reads as 0, and all 15 `layout_live` tests (several open brand-new databases) pass. The check is in surrealastic, not step 6's "Serve", because a counting owner there sees the hook calls directly. Step 5 gained "Lease before schema" (`lease_before_schema` in `tests/layout_live.rs`): a second holder's `Layout::open` fails with `lease is held`, its `schema` hook is never called, and no copy gets its table. On the old order the hook ran 3 times (commit set and both shards); now it runs 0 times.

## 9. `migrate_surreal` writes DDL outside the hook

**Severity:** Low

`migrate_surreal` ([migrate.rs](../../../../crates/venus-graph/src/migrate.rs)) is left over from step 3. It connects to each node and defines the graph or search schema in database `⟨WORKSPACE_ID⟩`. That is not a shard database or a commit set database. `serve` no longer calls it, but step 3's tests still do. It leaves a stray database on each node and is the one place Venus writes DDL outside the `schema` hook.

**Fix.** Move step 3's "Graph has no index" and "Search has no graph" tests onto the databases `ensure` creates (`graph_database(ws)`, `shard_database(ws, epoch, shard)`), the same way step 6's "Schema hook" does. Then delete `migrate_surreal`.

**Status:** Fixed (2026-11-11). `crates/venus-graph/src/migrate.rs` and its export are gone. Venus now has no DDL path besides the `schema` hook. In `tests/schema.rs`, "Graph has no index" and "Search has no graph" migrate a scratch Postgres, add a 2-shard wiki, and open it through the layout twice (the second open is the old "second migrate still applies"). They then check the graph database and every shard database on both search nodes, and remove those databases at the end. The scratch Postgres container name now carries a tag, so these tests and "Allocation" no longer remove each other's container when they run in parallel. The step 3 Work, scenarios, and How fail rule in plan.md describe the layout path.

A correction to the description above: on :28730, namespace `graph` database `⟨WORKSPACE_ID⟩` is not stray. `graph_database(ws)` is `ws`, so it is the fixture wiki's commit-set database, and `migrate_surreal` wrote DDL into a live replicated database. On the search nodes, namespace `search` database `⟨77e4a2b1-8b40-5979-a73c-fd4477216d00⟩` is stray (shard databases are `{ws}_{epoch}_{shard}`) and nothing reads it. Earlier runs left it on local :28731 and :28732 volumes; remove it there with `USE NS search; REMOVE DATABASE ⟨77e4a2b1-8b40-5979-a73c-fd4477216d00⟩;`. Do not remove the graph one.

## 10. Smaller deviations

**Severity:** Low

| Item | Where | Fix |
| --- | --- | --- |
| `Cluster::read` and `Layout::read` load the map from Postgres on every call, and `read_shard` runs a 400 ms TCP probe per copy per read. Only tests use them; the router is correct. | `cluster.rs`, `layout.rs` | Mark them test-only, or route them through `Router`. |
| `Cluster::read` decides `behind` by searching the reply text for the word `behind`. | `cluster.rs` | Classify the thrown error, as `router.rs` does. |
| `search()` needs a `&Layout` for the `lagging` flag, so a `serve` that does not hold the lease cannot answer `@@`. | `query.rs` | Make `layout` optional and leave `lagging` unknown without it. |
| `exact()` filters on `mention.norm` with no index on the graph, so it scans the table. | `query.rs`, `schema.rs` | Add a plain (not `SEARCH`) index on `mention.norm` to the graph schema. |
| The SurrealDB containers run as `user: "0:0"`, because the image user cannot write to a new named volume. | `docker-compose.yml` | Add an init step that sets the owner of `/data`, then run as 65532. |

**Status (2026-11-11):**

| Item | Status | What changed |
| --- | --- | --- |
| `Cluster::read` | Done | Deleted. Nothing called it. |
| `Layout::read` | Done | Each shard set's copies are loaded once at `Layout::open`, and copy state comes from the writer. A read makes no Postgres query and no TCP probe. An in-sync copy that does not answer within `SEARCH_SHARD_TIMEOUT_MS` fails over and lists `timeout`. A thrown `behind` lists `behind`. A rejected statement is returned as that error. Tests: `layout_read_stays_in_memory` (source check: `read_shard` has no `cluster.copies`, `load_set`, `node_ready`, or `pool()`, and `Cluster::read` is gone) and step 5's "Read timeout" (`read_timeout`). |
| `Cluster::read` text match on `behind` | Done | Went with the function. |
| `search()` needs a layout | Done | `search` takes `Option<&Layout>`. `SearchOut.lagging` is `Option<bool>`: `None` without a layout. Step 8 gained "Without lease" (`without_lease` in `tests/query.rs`). |
| `exact()` scans `mention` | Done | The graph schema defines `mention_norm` on `mention.norm`, a plain index; the graph still has no `SEARCH` index. The `schema` hook applies it to existing graph databases on the next open. store.md lists it. "Graph has no index" now `EXPLAIN`s the exact query and requires `Iterate Index` on `mention_norm`. |
| Container user | Done (init container, chosen 2026-11-11) | The image has `/data` owned by root, so a new named volume is root-owned. `docker-compose.yml` adds a one-shot `surreal-graph-init`, `surreal-search-0-init`, and `surreal-search-1-init` (busybox 1.36, profile `graph`, root with `CHOWN` only, no network). Each changes the owner of whatever under its node's `/data` is not already 65532, so a second run is a no-op. Each node `depends_on` its init with `service_completed_successfully`, and the `user: "0:0"` override is gone. The tests' 11 `compose up` calls dropped `--no-deps`, so a fresh volume still gets its init step; their only dependency is that init service. The tests' fallback scratch SurrealDB containers no longer run as root: they write `rocksdb:/tmp/graph.db`. Step 2's "Three processes" now checks that each node runs as 65532 and its init exited 0. Existing local volumes were switched in place: before and after, the graph node had 5 databases and :28731 had 9, unchanged, and no file under `/data` is left that is not owned by 65532. |

All surrealastic suites and the venus-graph `recon`, `compose`, `schema`, `project`, `query`, and `enqueue` suites pass.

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

**Status (2026-11-11):**

| Step | Gap | Test | Result |
| --- | --- | --- | --- |
| 4 | Replay sends not counted | In-flight counters are now per copy (`{set}\|{node}`): lanes of different sets on one node no longer add up. `replay_copy` counts its sends through `writer.enter_send` / `leave_send`. `peak_in_flight` takes the set id. New step 5 scenario "One in flight with catch-up" (`one_in_flight_with_catch_up`). | **Fails as expected**: 2 entries in flight on :28732 in both runs. This is issue 3. It is `#[ignore]`d with that reason, and copies still catch up to the head. Remove the ignore when recover.md step 1 lands. |
| 5 | Refill's "after `L0`" pass never ran | `fault`-only `hold_refill` / `refill_waiting` pause the refill right after it reads `L0`. New scenario "Refill tail" (`refill_applies_commits_after_l0`) lands a commit there with the pump held. | Passes. With the "after `L0`" branch disabled it fails, so the test covers that branch. |
| 5 | Write during revive | `queue_order_under_revive` (issue 1) | Passes |
| 6 | "Graph not acked" did not check the job | `graph_not_acked_job` in `project_live` runs a claimed `graph_jobs` row through a paused graph, then a retry. | Passes, after a fix. `write_job` marked the row `failed` on every error, so a job whose graph write was not acked waited for the next flush. The new `run_job` (which `write_job` calls) leaves it `pending`, releases the claim, and records `attempts` and `last_error`. Only `key collision` or an invalid doc id marks it `failed`. |
| 6 | "New wiki" bypassed `serve()` | `serve_holds` checks that the workspace `serve` created has `shard_count = 1` and one search set. | Passes |
| 6 | Shrinking doc | `shrinking_doc` (issue 2) | Passes |

All surrealastic suites (`layout_live` 17 passed, 1 ignored) and the venus-graph `recon`, `compose`, `schema`, `project`, `query`, and `enqueue` suites pass.

Re-checked 2026-11-11 after the issue 7 doc revision: `refill_applies_commits_after_l0`, `queue_order_under_revive`, `empty_shard_refills_from_the_commit_set`, and the venus-graph `project` suite pass. `--ignored one_in_flight_with_catch_up` still fails on issue 3 (`n28732 … had 2 entries in flight at once`).

## 12. Stale plan text

**Severity:** Low

- [plan.md](./plan.md) step 3, "Allocation", still describes four `search_allocation` rows. The test checks `layout_db` and `repl_copy`, which is correct since step 6. Update the Work and Pass text to match.
- [recover.md](./recover.md) step 1 says the writer adds a re-check of lagging copies. `Layout` already has one: the probe loop plus `fetch_log`. Reword step 1 to say it moves that work onto the set's queue (issue 3) and removes the in-memory `remembered` log.

**Status:** Fixed (2026-11-11).

- **plan.md step 3.** The Work bullet says what `migrate_allocation` leaves since step 6: one `layout_db` row (`shard_count = 2`, `replica_count = 1`, `shard_ack = 1`), and `repl_copy` rows putting the commit set on node 0 and each shard set on nodes 1 and 2. The step 3 tables are dropped. "Allocation" and the How line check that a second migrate leaves the layout unchanged, which is what the `allocation` test asserts.
- **recover.md step 1.** It starts from what exists: `probe_set` every `REPL_PROBE_MS`, `recover_copy`, and `replay_copy` with `remembered` plus `fetch_log`. It lists three changes: sends go through the copy's lane and the set's queue (issue 3), `remembered` is removed so catch-up reads only `_repl_log` one slice at a time, and a live `gap at N` starts catch-up without dialing on the write path. Step 1 gained the scenario "One in flight with catch-up": the ignored step 5 test passes with the ignore removed. The summary rows in recover.md and plan.md step 10 match.

## Fix order

1. **Issue 1.** Queue before apply, plus its step 5 scenario. This is a correctness bug in shipped code, and the fix is small.
2. **Issue 2.** `prev_rids` deletes, plus its step 6 scenario. This is a correctness bug in the Venus path that runs today.
3. **Issue 6.** A per-layout write lock. It is a one-line guard, and it closes the same ordering hole as issue 1 from the other direction.
4. **Issue 4.** No dialing on the write path. It is independent of the others, and step 10's catch-up tests would be noisy without it.
5. **Issue 5.** Range reads for `_layout_item` and `_layout_commit`. recover.md steps 7 and 8 (refill after trim, queue rebuild on takeover) build on these readers.
6. **Step 10 prerequisite: the two-fence guard** ([scale.md — guarded write](../scale.md#guarded-write)). Change `guard.rs` and `link::apply`, and keep the step 4 `live` tests passing.
7. **Issue 3**, as recover.md step 1. Catch-up moves onto the lane and the set's queue.
8. **Issue 7**, as recover.md step 3 (the `refused` state) and steps 6 and 7 (repair).
9. **Issues 8, 9, 10, 11, 12.** These are cleanup and can be done in any order alongside step 10. Do issue 12's plan text before recover.md step 1 starts.

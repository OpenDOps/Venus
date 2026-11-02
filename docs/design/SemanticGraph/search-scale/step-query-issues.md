# Step 8 review

Review of the search router after `cargo test -p venus-graph --test query` passed (2026-10-24). The test covers the plan’s scenarios. The gaps below are in the code those tests exercise: `Router::read_set` / `read_layout` in `crates/surrealastic/src/router.rs`, and `search` / `exact` in `crates/venus-graph/src/query.rs`.

| Severity | Issue | Status | Where it shows |
| --- | --- | --- | --- |
| High | [1. A failed hedge aborts the primary](#1-a-failed-hedge-aborts-the-primary) | Done | A hedge error ejects that copy and the first copy is left running |
| High | [2. Cancelling a read leaves the query running](#2-cancelling-a-read-leaves-the-query-running) | Done | Hydrate uses its budget as the read timeout, and dropping a read aborts the query |
| High | [3. Any error other than `behind` ejects the node](#3-any-error-other-than-behind-ejects-the-node) | Done | A rejected statement is returned as that error and the node stays eligible |
| High | [4. Every search reads Postgres to decide lag](#4-every-search-reads-postgres-to-decide-lag) | Done | The pack compares the writer’s commit head with cursors it has applied |
| High | [5. A dead `LISTEN` reloads the map in a loop](#5-a-dead-listen-reloads-the-map-in-a-loop) | Done | A dropped notify connection backs off and connects again |
| Medium | [6. Shards are read one after another](#6-shards-are-read-one-after-another) | Done | Every shard starts together, and each keeps its own timeout |
| Medium | [7. `min_commit` treats a failed health probe as `behind`](#7-min_commit-treats-a-failed-health-probe-as-behind) | Done | The cursor check decides `behind`; a silent copy is `timeout` |
| Medium | [8. A hung primary and a failed hedge are not ejected](#8-a-hung-primary-and-a-failed-hedge-are-not-ejected) | Done | A shard timeout ejects every copy that did not answer |
| Medium | [9. Hydrate keeps one heading per document](#9-hydrate-keeps-one-heading-per-document) | Done | Hydrate matches the heading record id, so two headings stay two hits |
| Medium | [10. Packs cannot pass `min_lsn`](#10-packs-cannot-pass-min_lsn) | Done | `exact` and hydrate take `min_lsn`, and a short copy fails over |
| Medium | [11. The picker is a total order, and the hedge is invisible](#11-the-picker-is-a-total-order-and-the-hedge-is-invisible) | Done | Two copies are chosen at random, and a hedge counts as in-flight |
| Low | [12. One pick lock, and p95 allocates inside it](#12-one-pick-lock-and-p95-allocates-inside-it) | Done | Every set in the process waits on one lock |

## 1. A failed hedge aborts the primary

**Severity:** High

`read_set` starts the second copy after the primary’s p95 (floor 20 ms). The `select` treats the hedge finishing as the end of the read. On that arm it aborts the primary and, if the primary is still in flight, calls `drop_node`, which disconnects its socket. A backup that refuses the connection in a few milliseconds therefore returns `timeout` and tears down the copy that was still working.

```mermaid
sequenceDiagram
    participant Caller
    participant Router
    participant Primary
    participant Hedge
    Caller->>Router: read_set
    Router->>Primary: query
    Note over Router: p95 elapsed, one hedge
    Router->>Hedge: same query
    Hedge-->>Router: connection error
    Router->>Primary: abort and disconnect
    Router-->>Caller: timeout
```

**Fix.** Wait for the primary after a hedge error. Eject only the copy that failed. Return the primary’s answer when it succeeds. Return an error only when every candidate that was started has failed, or the shard timeout elapses.

**Status:** Fixed. `REPL_SPECULATIVE=hedge` (the default) still starts the second copy after that copy’s p95. `failover` starts it only after an error. Either way, a second copy that fails is ejected and the first copy is left running.

## 2. Cancelling a read leaves the query running

**Severity:** High

`search` limits hydrate to `SEARCH_HYDRATE_MS` (100 ms) with `tokio::time::timeout`. Inside that budget, `hydrate` calls `read_set` with the shard timeout (2 s). `read_set` bumps in-flight, then `spawn`s the SurrealDB call. Dropping the `read_set` future detaches that task. Tokio does not abort a `JoinHandle` on drop. The task keeps the node’s connection gate until SurrealDB’s query timeout (8 s), and the in-flight count is never decremented because the loop that would decrement it is gone.

```mermaid
sequenceDiagram
    participant Search
    participant Hydrate
    participant ReadSet
    participant Graph
    Search->>Hydrate: budget 100ms
    Hydrate->>ReadSet: timeout 2s
    ReadSet->>Graph: spawn query, inflight + 1
    Note over Hydrate: 100ms elapses
    Hydrate--xReadSet: drop the future
    Note over Graph: task still holds the connection gate
    Graph-->>Graph: finishes up to 8s later, inflight stays +1
```

**Fix.** Pass the hydrate budget into `read_set` as its timeout. On timeout and on drop, abort the spawned tasks and decrement in-flight. A `Drop` guard on the in-flight bump is the reliable form, because the caller can cancel for other reasons too.

**Status:** Fixed. Hydrate passes `SEARCH_HYDRATE_MS` as the `read_set` timeout. A guard on the in-flight bump aborts the spawned queries and decrements the count when the read is dropped.

## 3. Any error other than `behind` ejects the node

**Severity:** High

`finish_err` ejects the node for 5 s unless the error string contains `behind`. `reason` then turns every other error into `timeout`. A statement SurrealDB rejects (parse error, missing field, a bad `@@`) takes the same path as a dead process. The node leaves every set, including shards that did not run the statement. The next `read_set` finds no candidate and returns `behind`, so a query bug is reported as a stale copy.

```mermaid
sequenceDiagram
    participant Caller
    participant Router
    participant Node
    Caller->>Router: read_set
    Router->>Node: query
    Node-->>Router: statement error
    Router->>Router: eject node for 5s
    Router-->>Caller: timeout
    Caller->>Router: next read of any set on that node
    Router-->>Caller: behind
```

**Fix.** Eject on a connection error and on a timeout. Return a statement error as its own reason and leave the node eligible. Keep `behind` for the cursor and `applied_lsn` checks only.

**Status:** Fixed. A parse or field error is returned as that error and does not eject the node. A connection error or a shard timeout still ejects the copy for 5 s. `behind` stays the cursor and `applied_lsn` result.

## 4. Every search reads Postgres to decide lag

**Severity:** High

The shard reads use the in-memory map. After the merge, `search` calls `Layout::lag()`. For each shard, `lag` loads `repl_copy` and `repl_set` from Postgres, probes the copy, and reads `_layout:cursor`. The plan says a query does not read Postgres. A probe that fails makes `cursor` return 0, so `behind` becomes the whole commit head and `SearchOut.lagging` is true while the shard is only unreachable. If `lag` itself returns an error, `search` reports not lagging.

```mermaid
sequenceDiagram
    participant Search
    participant Router
    participant Layout
    participant Postgres
    participant Shard
    Search->>Router: read shards from the cached map
    Router-->>Search: hits
    Search->>Layout: lag()
    Layout->>Postgres: repl_copy and repl_set
    Layout->>Shard: cursor probe
    Shard--xLayout: no answer
    Layout-->>Search: cursor 0, behind = commit head
    Search-->>Search: lagging true
```

**Fix.** Compare the commit head the writer already has with the cursors on the cached copies. A probe failure stays unknown and does not flip `lagging`. The pack reads that flag from memory.

**Status:** Fixed. `search` uses `cached_lag`, the commit head and the shard cursors this process has applied. A shard with no remembered cursor stays unknown and does not mark the pack lagging. The query does not read Postgres for that flag.

## 5. A dead `LISTEN` reloads the map in a loop

**Severity:** High

`spawn_reload` ignores the error from `PgListener::recv`. On a closed connection `recv` returns immediately, the branch runs `refresh` (full reads of `repl_set`, `repl_copy`, and `layout_db`), and the loop starts again. `stop` is never set, so dropping the `Router` does not end the task: the task holds the `Arc` and keeps the pool alive. A failed `listen` at startup is also left as `None` and is not opened again; only the 30 s timer remains, until a later `recv` error starts the spin.

```mermaid
sequenceDiagram
    participant Task
    participant Postgres
    Task->>Postgres: LISTEN repl_map
    Postgres--xTask: connection closed
    loop recv returns immediately
        Task->>Postgres: load repl_set, repl_copy, layout_db
    end
```

**Fix.** On `recv` error, drop the listener, back off, and connect again. Set `stop` when the last `Router` is dropped and abort the task. A failed reload keeps the old map, which `refresh` already does.

**Status:** Fixed. A `recv` error drops the listener, waits with a growing backoff, and connects again. A failed listen at startup is retried the same way. The last `Router` drop sets `stop` and aborts the task. A failed reload still keeps the old map.

## 6. Shards are read one after another

**Severity:** Medium

`read_layout` walks `0..shard_count` and awaits each `read_set` before starting the next. Each call has its own `SEARCH_SHARD_TIMEOUT_MS` (2 s). A shard that hangs uses the whole timeout before the caller sees the hits the other shards already have. With two shards, one dead copy adds about 2 s to every unscoped `@@`.

```mermaid
sequenceDiagram
    participant Caller
    participant Router
    participant Shard0
    participant Shard1
    Caller->>Router: read_layout, no key
    Router->>Shard0: query
    Shard0-->>Router: hits
    Router->>Shard1: query
    Note over Shard1: hangs until 2s
    Shard1-->>Router: timeout
    Router-->>Caller: hits and partial
```

**Fix.** Start every shard together. Apply the 2 s timeout per shard. Merge whatever has arrived when each shard settles, and list the ones that did not in `partial`.

**Status:** Fixed. `read_layout` starts every shard together. Each shard keeps the shard timeout. Arrivals are merged as they settle, and a shard that does not answer is listed in `partial`.

## 7. `min_commit` treats a failed health probe as `behind`

**Severity:** Medium

When `min_commit` is set, `read_set` calls `ready` before the cursor check. `ready` runs `node_ready` on each copy, one after another. Each probe opens a TCP connection and waits up to 400 ms. A copy that fails the probe is removed. If none remain, the shard’s reason is `behind`, without reading `_layout:cursor.commit`. A search after a job always passes `min_commit`, so this probe is on that path. A slow accept is reported as a stale cursor.

```mermaid
sequenceDiagram
    participant Search
    participant Router
    participant Copy
    Search->>Router: read_set, min_commit
    Router->>Copy: TCP health, up to 400ms
    Copy--xRouter: no HTTP answer
    Router-->>Search: partial reason behind
    Note over Copy: cursor was never read
```

**Fix.** Send the cursor check to the copy and let `THROW "behind"` decide. Use the shard timeout for a copy that does not answer, and list that as `timeout`. Keep `behind` for a copy that answered and whose commit is short, and for the case where no in-sync copy remains.

**Status:** Fixed. `read_set` no longer probes TCP before `min_commit`. The guarded read throws `behind` when the copy answers and its cursor is short. No in-sync copy is still `behind`. A copy that does not answer uses the shard timeout and is `timeout`.

## 8. A hung primary and a failed hedge are not ejected

**Severity:** Medium

A connection error on the first copy calls `finish_err`, which ejects that node for 5 s and tries the next copy. A hedge that returns an error does the same for that copy and leaves the first copy running (issue 1). A primary that hangs until the shard timeout used to be disconnected and left eligible, so the next request dialed it again.

```mermaid
sequenceDiagram
    participant Router
    participant Primary
    participant Next
    Router->>Primary: query
    Note over Primary: no bytes until the shard timeout
    Router->>Primary: abort and disconnect
    Note over Router: ejected set unchanged
    Router->>Primary: next read picks it again
    Next-->>Router: not tried for this timeout
```

**Fix.** On the shard timeout, eject every copy that was started and did not answer. A hedge connection error now ejects that copy and keeps waiting for the primary.

**Status:** Fixed. A shard timeout ejects every copy that was started and did not answer. A hedge connection error ejects that copy and leaves the first copy running.

## 9. Hydrate keeps one heading per document

**Severity:** Medium

`hydrate` stores graph rows in a `HashMap` keyed by `doc_id`. `keep_or_drop` copies `text` and `block_id` from that one row onto every search hit with the same `doc_id`. Two headings of one document both show the last row inserted. A graph row whose `title` is null is skipped, and `keep_or_drop` then drops the hit, the same as a deleted document. The fixture has one heading per doc, so the test does not see this.

```mermaid
sequenceDiagram
    participant Search
    participant Hydrate
    participant Graph
    Search->>Hydrate: heading docah, heading doca2
    Hydrate->>Graph: SELECT headings WHERE doc_id INSIDE
    Graph-->>Hydrate: two rows for doca
    Note over Hydrate: map keeps one row under doca
    Hydrate-->>Search: both hits use that row's text and block_id
```

**Fix.** Match on the record id. A heading’s id is `heading:[docId, blockId]`; other tables keep their own id shape. Drop a hit only when that id is absent. An empty title stays on the hit. Design: [heading keys](./heading-keys.md). Step 9 of [the plan](./plan.md#9-step-heading-keys).

**Status:** Fixed. Hydrate matches `heading:[docId, blockId]`. Two headings of one doc stay two hits. A hit is dropped only when that record id is missing. An empty title stays.

## 10. Packs cannot pass `min_lsn`

**Severity:** Medium

The plan’s pack read uses an in-sync graph copy at the `min_lsn` of the job that produced the pack. `exact` takes a norm and always calls `read_set` with `min_lsn = None` and `LIMIT 20`. `search` can pass `min_commit` for the search shards. The graph hydrate passes neither `min_commit` nor `min_lsn`. A graph copy that is in sync and still short of the job can answer.

```mermaid
sequenceDiagram
    participant Pack
    participant Exact
    participant Graph
    Pack->>Exact: norm of the job
    Exact->>Graph: SELECT mention, no min_lsn
    Graph-->>Exact: row from a copy behind the job
    Exact-->>Pack: hit
```

**Fix.** Add `min_lsn` to `exact` and to the graph read inside `search`. The guard that already wraps `_repl:state.applied_lsn` fails that copy over.

**Status:** Fixed. `exact` and the graph read inside `search` take `min_lsn`. A copy whose `applied_lsn` is short of that position throws `behind` and the read fails over.

## 11. The picker is a total order, and the hedge is invisible

**Severity:** Medium

The plan picks two candidates at random, then the one with fewer in-flight requests, then the lower recent latency. `order` sorts every eligible copy by in-flight, then p95, then node id. With two copies the random pair is both copies, and the spread test passes because concurrent reads alternate in-flight. The tie is still always the lower node id. The hedge does not increment in-flight, so a node serving many backups still looks idle. `note_hit` records time since `read_set` started, so a hedge win stores the hedge delay as that copy’s latency and later p95 waits grow.

```mermaid
sequenceDiagram
    participant Router
    participant Copy1
    participant Copy2
    Router->>Router: sort by inflight, p95, node id
    Router->>Copy1: primary, inflight + 1
    Note over Router: 20ms, hedge inflight unchanged
    Router->>Copy2: hedge
    Copy2-->>Router: first answer
    Note over Router: Copy2 latency sample includes the 20ms wait
```

**Fix.** Choose two eligible copies at random, then apply in-flight and p95 inside that pair. Increment in-flight for the hedge and decrement it when the hedge finishes. Record the sample from that copy’s own start, not from the start of `read_set`.

**Status:** Fixed. The read draws two eligible copies, then orders that pair by in-flight, p95, and node id. A hedge increments that copy’s in-flight count and drops it when the hedge ends. The latency sample starts when that copy is sent.

## 12. One pick lock, and p95 allocates inside it

**Severity:** Low

`pick` is one `Mutex<()>` for the whole router. Every shard read and the graph hydrate take it, then `order` locks `inflight` and `latency` and calls `p95` from the sort comparator. `p95` allocates a `Vec` and sorts it on each comparison. Two copies make this cheap. It grows with concurrent wikis and with more samples (the window is 32).

```mermaid
sequenceDiagram
    participant ReadA
    participant Pick
    participant ReadB
    ReadA->>Pick: lock
    Pick->>Pick: sort, allocate p95 samples
    ReadB->>Pick: wait
    Pick-->>ReadA: primary chosen
    Pick-->>ReadB: lock
```

**Fix.** Keep the lock per node, or per set, long enough to read in-flight and increment the winner. Cache p95 when a sample is pushed in `note_hit`, and read that cached value under the lock.

**Status:** Fixed. Each node has its own lock, taken in node-id order, and held only long enough to read in-flight and cached p95 and to increment the winner. `note_hit` stores p95 when a sample is pushed, and the pick reads that duration.

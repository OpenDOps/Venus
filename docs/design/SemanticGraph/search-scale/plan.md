# Search cluster


|               |                                                                                     |
| ------------- | ----------------------------------------------------------------------------------- |
| **planId**    | `ss-cluster`                                                                        |
| **Milestone** | [M5](../../M5/README.md). Board 1 of the [semantic graph](../README.md#boards). Search design: [README](./README.md). |
| **Duration**  | About 6 weeks. The replication layer and the layout (steps 4, 5, 10, and 11) are about half of it. |
| **Board**     | [SS.state.yaml](./SS.state.yaml)                                                    |
| **Audit**     | [scale-audit.md](./scale-audit.md) (2026-12-04–06): the shipped steps 1–13 read as one system. decisions D1–D19 taken (D7 and D13 on 2026-12-13, D17–D19 on 2026-12-21) and written into [scale.md](../scale.md). Its fix order runs before step 14. [Step 16](#16-step-security-audit) reruns `security-audit-review` on the code. |


Graph role, replication, and write order: [scale.md](../scale.md). Graph schema: [store.md](../store.md). Flush queue this must not join: [LiveSnapshot HA](../../LiveSnapshot/high-availability.md).

This board builds everything [scale.md](../scale.md) designs: **surrealastic** (`crates/surrealastic`, replication and layout), the search cluster on it, three graph copies, recovery, failure detection, backups, and shard splits. Each search node is a full SurrealDB server with the **search schema only**. Every search shard and every wiki graph is a replica set of equal copies, written with a fence, a contiguous `lsn`, and a per-copy `_repl_log`. HA default is three search nodes and `replica_count = 1` ([README — high availability](./README.md#high-availability)).

Steps 4–11 run on two search nodes and one graph node, so a search copy can be lost while writes and reads continue. Step 12 adds the third search node, so a replacement copy can land while the dead node is still gone. Step 13 gives the graph three copies acked on two. Step 14 adds backups and the log archive. Step 15 splits shards online. Step 16 reruns the security audit: one run over the shipped writer, then a separate run each for the archive, the split, and deploy.

## Where the board is

Steps 1–13 are done (step 9 on 2026-11-01, step 10 on 2026-11-30, step 11 on 2026-12-03, steps 12 and 13 on 2026-12-04). Steps 14, 15, and 16 are not started. [M4](../../M4/README.md) is closed. Detail per step is the [summary](#steps-summary) below.

**Shipped.** Compose profile `graph` runs SurrealDB `v2.7.0`: one graph node (`:28730`, namespace `graph`, no `SEARCH` index) and two search nodes (`:28731`, `:28732`, namespace `search` only), one volume and a 1 GB cap each. Both search nodes have the BM25 indexes. Postgres holds the fixture wiki in `layout_db` (`shard_count` 2, `replica_count` 1); `search_cluster`, `search_node`, and `search_allocation` are gone. `crates/surrealastic` replicates any SurrealDB database and lays one out: the `repl_*` map, `layout_db`, a fenced writer lease, a guarded `_repl_log` in the same transaction as the data, fan-out with ack, rendezvous placement, and TLS. A layout write commits on one set, records each item in `_layout_item` and the commit’s item list in `_layout_commit`, then applies by `key % shard_count`, including a cursor entry on a shard with no items. A shard that cannot ack stays queued and is rebuilt from `_layout_commit` after its cursor. Refill reads the item table, not a sibling shard. The crate has no page, doc, or field hash. `venus-graph` projects one job with one `layout.write`: `hkey` is the item key, `doc_id` is the item, and `serve` holds `writer:{ws}`. After `last_flushed` commits, the sidecar upserts `graph_jobs`. `serve` claims that row with `SKIP LOCKED` and, with no fixture, records the sha. `serve` also starts the search router. `venus_graph::search` and `venus_graph::exact` read through it: a named doc is one shard, and a query does not read Postgres.

**Layers.** The same six as [scale.md](../scale.md#layers). Replication and the layout are shipped.

| Layer | Shipped | Still to build |
|---|---|---|
| **Venus** (`venus-graph`) | [6](#6-step-project) one `layout.write` per job, `hkey` as the item key, migrate into `layout_db`, `serve` holds the writer lease. [7](#7-step-enqueue) `graph_jobs` after flush; `serve` claims with `SKIP LOCKED` while it holds the writer lease. [8](#8-step-query) the router: merged `@@`, one shard for a named doc, hedge, failover, hydrate. [9](#9-step-heading-keys) heading record ids, hydrate by `rid`. | — |
| **Layout** (surrealastic) | [5](#5-step-layout) commit set, `_layout_item`, `_layout_commit`, shard cursor, queued apply, refill, `schema` hook. [10](#10-step-recover) refill after a trimmed log, queue rebuild on takeover, a divergent shard copy refilled from the commit set. | [15](#15-step-split) split and rebuild. |
| **Replication** (surrealastic) | [4](#4-step-repl-core) log, fence, fan-out, placement. [10](#10-step-recover) catch-up, snapshot, takeover fence, occupied lsn, hole fill, divergence, retention. [13](#13-step-graph-copies) graph ack 2 of 3, majority takeover, divergence found at catch-up. | — |
| **Graph commit set** | Three copies with `GRAPH_COPIES=3` ([13](#13-step-graph-copies)), acked on two. The graph schema, and one commit per job (`page.hkey`, headings, mentions, edges, `_layout_item`). | [14](#14-step-backup) archive and restore. |
| **Search shards** | Three nodes ([12](#12-step-third-node)): join, replacement after the delay, draining, `removed`. One database per shard copy. Items land by `hkey % shard_count`, each row carrying `indexed_sha`. | — |
| **Postgres** | `repl_lease`, `repl_node`, `repl_set`, `repl_copy`, `layout_db`. Step 3’s `search_cluster` has been carried into `layout_db`. [11](#11-step-monitor) node state from the monitor, positions from the sweep. [12](#12-step-third-node) `repl_node_seq`, state `removed`. | — |

**Further, by step.**

| Step | Adds |
|---|---|
| [7](#7-step-enqueue) | `graph_jobs` after `last_flushed`. A down cluster does not fail a flush. |
| [8](#8-step-query) | Word search across shards: two choices, one hedge, failover, `min_commit`, hydrate from the graph. A named doc reads one shard. |
| [9](#9-step-heading-keys) | A heading is `heading:[docId, blockId]`. Hydrate matches that record id, so two headings of one doc stay two hits. |
| [10](#10-step-recover) | [Recover](./recover.md): a copy that missed entries catches up; a wiped copy returns by snapshot; a new writer keeps every acked entry and rebuilds the shard queue. |
| [11](#11-step-monitor) | Nodes go `suspect`, `down`, and `up`. Each set is green, yellow, or red. |
| [12](#12-step-third-node) | A third search node. A node down past the delay gets a replacement. `replica_count` stays 1. A removed node keeps its id. |
| [13](#13-step-graph-copies) | Three graph copies, acked on two. Losing one does not stop graph writes. |
| [14](#14-step-backup) | The graph log is archived before trim. A graph restores to any archived `lsn`. |
| [15](#15-step-split) | The fixture wiki goes from 2 shards to 4 while writes and reads continue. A shrink is a new `epoch`. |
| [16](#16-step-security-audit) | Security audit of the shipped writer, then of the archive, the split, and deploy, each its own run. |

## Shape

End state of this board:

```text
surreal-graph    :28730  node 0  pool graph    zone 0   a copy of each wiki graph
surreal-search-0 :28731  node 1  pool search   zone 1   copies by rendezvous
surreal-search-1 :28732  node 2  pool search   zone 2   copies by rendezvous
surreal-search-2 :28733  node 3  pool search   zone 3   step 12
surreal-graph-1  :28734  node 4  pool graph    zone 4   step 13
surreal-graph-2  :28735  node 5  pool graph    zone 5   step 13
venus-graph serve        writer, router, monitor; crates/surrealastic linked in
Postgres                 repl_lease, repl_node, repl_set, repl_copy, layout_db
REPL_ARCHIVE_URL         file:// in dev and tests, s3:// in production   step 14
```

In dev, `node_id` is the port minus 28730, and the zone is the `node_id`. `node_id`s are never reused. Tests read homes from `repl_copy`. They do not hardcode which nodes a set lands on. The dev shape seeds only under `VENUS_GRAPH_DEV_SHAPE`, when `repl_node` is empty, or when pool `graph` holds no node but the dev shape's. Join the first graph node before the first `serve` start (audit D19, taken 2026-12-21).

Venus passes `key = hkey`, `hkey` = first 8 bytes of `sha256(doc_id)`, big-endian, shifted right by 1. The layout applies `shard = key % shard_count` ([scale.md](../scale.md#shards)). The board’s fixture wiki uses `shard_count = 2`; a new wiki gets 1. With two copies per shard on two search nodes, both shards are on both nodes. Step 15 doubles the fixture wiki to 4 shards.

## Gate


| Steps    | When                                                                                          |
| -------- | --------------------------------------------------------------------------------------------- |
| **1–16** | When `dependsOn` is done. Step 7 hooks after `last_flushed`. [M4](../../M4/README.md) is closed. Step 16’s shipped run starts once steps 1–13 are done. Its archive run waits for step 14, and its split run waits for step 15. |




## Exit

1. Profile `graph` starts three graph copies (`127.0.0.1:28730`, `:28734`, `:28735`) and three search nodes (`:28731`, `:28732`, `:28733`). One volume each. Search nodes have no graph namespace.
2. `crates/surrealastic` has no Venus types. Every replicated write is a guarded log entry with `lsn`, `prev`, `prev_fence`, and `fence`, in one transaction with its data. Map in the `repl_*` tables and `layout_db`, no role column. Leases carry a `fence`.
3. Fixture docs: one `layout.write`. The commit set acks with the items in `_layout_item`, then the layout applies each item by `key` and moves that shard’s `_layout:cursor`. A stale fence is refused. A copy that missed an entry refuses the next one with `gap`. Entries stay within 256 items and 4 MiB. A shard with no acking copy stays queued and is applied when a copy returns, without a second write; a new writer rebuilds that queue from the cursors. Every new copy gets its schema from `ensure`.
4. `@@` merges every shard and never runs on a graph node. A named doc reads only `key % shard_count`. Two choices, one hedge after p95, failover in the same request, `min_lsn`, `partial` after 2 s, hydrate within 100 ms by record id, `unverified` when the graph does not answer. Two headings of one doc stay two hits. Reads continue while Postgres is down.
5. A lagging copy catches up from another copy’s `_repl_log` when that log is the history just chosen. A wiped or too-far-behind copy returns by snapshot plus catch-up. A writer takeover stores the new fence before it chooses a reference or appends. On a graph set it propagates the reference tip before any new lsn, and it keeps every acked entry. An entry the majority can ack without is left divergent. A write that committed on fewer copies than `ack` keeps that lsn until it is acked. A copy that refuses a body another copy committed is repaired (schema, then rebuild); the copies that committed are never rolled back. An lsn nobody committed, sitting under a newer lsn, is an empty log row. A divergent commit-set copy hands its tags to `lost`. A divergent shard copy is refilled from the commit set, not from its other copy or another shard; a shard copy that is only behind is caught up. The log is trimmed. A search shard with no copy, or with a cursor behind the trimmed commit log, is refilled from `_layout_item` on the commit set, never from a sibling shard.
6. Flush upserts `graph_jobs` after `last_flushed` and still commits if every SurrealDB process is down.
7. A third search node takes a new copy after one node is stopped past the delay, `replica_count` still 1, `shard_count` still 2.
8. Each wiki graph has three copies acked on two. Losing one graph copy loses no acked write and does not stop writes. Losing two stops graph writes; reads continue.
9. The monitor marks nodes `suspect`, `down`, and `up`. Health is green, yellow, or red per set.
10. Graph sets archive their log before trimming it and have a nightly export. A graph restores to any `lsn` in the archive. Losing every graph copy restores the graph from backup.
11. A split takes the fixture wiki from 2 shards to 4 while writes and reads continue. A shrink is a rebuild under a new `epoch`.
12. No LLM, no tree-sitter, no glossary scan, no graph UI. M1–M4 tests stay green.
13. The security audit of the shipped writer is closed, and so are the archive, split, and deploy runs once those steps exist. Every coverage row is `covered` or `not_applicable`.




## Non-goals


| Later                                               | Why not here                                                                  |
| --------------------------------------------------- | ----------------------------------------------------------------------------- |
| `replica_count = 2`                                 | Not the HA default. Placement tests still cover three copies.                 |
| Headings from sidecar, glossary, tree-sitter, regex | [Extraction](../extraction/plan.md). Fixtures only on this board.             |
| Re-extract from git in the graph `rebuild` hook     | Needs the next board’s extractor. Here the hook restores from backup, then re-runs fixture jobs. |
| Gist re-projection after the semantic pass          | Needs the semantic model.                                                     |
| Semantic model, NER, HNSW                           | NER is extraction, off by default. HNSW is [vectors](../vectors/plan.md). The model is [semantic](../semantic/plan.md). |
| Surrealastic as its own proxy binary                | [scale.md](../scale.md#why-a-layer-not-a-surrealdb-patch) allows it without a design change. A library is enough now. |
| SurrealDB Enterprise, Raft between SurrealDB nodes  | Postgres chooses the writer. The layer replicates the log.                    |
| Tantivy instead of SurrealDB `SEARCH`               | [Tantivy](../tantivy/plan.md), after this board’s read path. This board keeps SurrealDB `SEARCH`. |




## Constraints

1. Search nodes run `surrealdb/surrealdb:v2.7.0`. Schema is namespace `search` only.
2. Order: one `layout.write`. The commit set acks per its policy. The layout then applies items to every `in_sync` shard copy in parallel (acked on one). A failed copy is `lagging` and the cluster is yellow. The caller does not see the shard.
3. One fenced writer per wiki, through `crates/surrealastic`. Copies of one set are in distinct zones. No leader among copies. Copies never connect to each other.
4. Catch up a graph copy from another copy of **that** set’s `_repl_log`, or by snapshot, when that copy is the reference tip and the fill happens before any new lsn. An entry the majority can ack without stays divergent. Refill a search shard from `_layout_item` and `_layout_commit` on the commit set when it has no copy, its cursor is behind the retained commit log, or a copy of it is divergent. A shard copy that is only behind its other copy is caught up from that copy’s `_repl_log`. Not from another shard, not from markdown while a graph copy or backup exists.
5. Postgres is not on the per-write or per-read path. It is written when a lease is claimed or renewed, or a node or copy changes state.
6. SurrealDB WebSocket RPC for writes, catch-up, and reads. HTTP `/export`, `/import`, `/health`. No gRPC, no compression, no second port on a SurrealDB node.
7. Every default in [scale.md — defaults](../scale.md#defaults) is an environment variable of that name. Tests set the timers low; they do not change the rules.
8. Block cache is set from each container’s cap (1 GB cap, 64 MB cache).
9. Hub and browser do not open these ports.
10. `graph_jobs` is not flush `jobs`.



## Design coverage

Every section of [scale.md](../scale.md) and the step that builds it.

| scale.md                                        | Step |
| ----------------------------------------------- | ---- |
| The replication layer, replica sets and policy  | 4 (generic), 6 (Venus sets), 13 (graph policy) |
| The layout, commit set, key, queued apply, refill | 5  |
| Item table `_layout_item`, shard cursor, `read` with `min_commit`, `lag` | 5; Venus items in 6; fresh reads in 8; refill after trim and queue rebuild in 10 |
| Schema: `schema(set)`, `ensure`, `define` entries | 5 (generic), 6 (Venus statements) |
| The log, guarded write, body rule               | 4    |
| Write path: one write, graph body, items        | 6    |
| Write path: fan-out, one in flight, ack, `REPL_LAG_MAX` | 4 |
| Write path: occupied lsn, empty hole fill, takeover fence | 10; graph short-of-ack in 13 |
| Protocol, TLS                                   | 4 (WebSocket, TLS), 10 (export and import), 11 (probe) |
| Catch-up, snapshot, writer takeover, divergence | 10; graph quorum in 13 |
| Log retention                                   | 10; archive before trim in 14 |
| Backups, point-in-time restore                  | 14   |
| Read path                                       | 8; heading record ids in 9 |
| Placement (rendezvous, zones, weight)           | 4    |
| Replacement and join, draining                  | 12   |
| Shards: `hkey` as the item key, new wiki gets 1 | 6    |
| Shards: split, epoch rebuild, trigger, cap      | 15   |
| Failure detection, health                       | 11; health levels from 4 |
| Node ids from `repl_node_seq`, state `removed`  | 12   |
| Restore, case by case                           | 10, 11, 12, 13, 14 |
| Security audit of the shipped writer, then archive, split, and deploy | 16 |
| Postgres tables, lease statement                | 4 (`repl_*`), 5 (`layout_db`) |
| Compared with Elasticsearch; Tantivy upgrade    | [Tantivy](../tantivy/plan.md), optional board 4. This board keeps SurrealDB `SEARCH`. |



## Steps summary

What each step **adds** to the product (not how to test it — that is under each step). Mark **status** on the step when the [board](./SS.state.yaml) moves.


| #                         | id                                          | Proves                                                                                       |
| ------------------------- | ------------------------------------------- | -------------------------------------------------------------------------------------------- |
| [1](#1-step-recon)        | [`step-recon`](#1-step-recon)               | ✅ **done.** Full binary, search schema only. P=2, R=1. HA target is 3 nodes, R=1.           |
| [2](#2-step-compose)      | [`step-compose`](#2-step-compose)           | ✅ **done.** Graph + two search nodes, three volumes.                                         |
| [3](#3-step-schema)       | [`step-schema`](#3-step-schema)             | ✅ **done.** Search indexes on :28731 and :28732. Allocation rows.                              |
| [4](#4-step-repl-core)    | [`step-repl-core`](#4-step-repl-core)       | ✅ **done.** `surrealastic` replication: map, leases, guarded log, fan-out with ack, placement, TLS. |
| [5](#5-step-layout)       | [`step-layout`](#5-step-layout)             | ✅ **done.** `surrealastic` layout: commit set, `_layout_item`, `key % shard_count`, shard cursor, queued apply, refill, `schema` hook. |
| [6](#6-step-project)      | [`step-project`](#6-step-project)           | ✅ **done.** Venus bodies on the layout: `hkey` as `key`, `doc_id` as item, `search_cluster` migrated into `layout_db`, one write per job. |
| [7](#7-step-enqueue)      | [`step-enqueue`](#7-step-enqueue)           | ✅ **done.** `graph_jobs` after flush. A down cluster does not fail a flush. One writer claims the row. |
| [8](#8-step-query)        | [`step-query`](#8-step-query)               | ✅ **done.** Router: map cache, two choices, hedge, failover, `min_lsn`, merge, hydrate. A named doc reads one set. |
| [9](#9-step-heading-keys) | [`step-heading-keys`](#9-step-heading-keys) | ✅ **done.** Heading id `heading:[docId, blockId]`. Hydrate matches `rid`, so two headings of one doc stay two hits. |
| [10](#10-step-recover)      | [`step-recover`](#10-step-recover)           | ✅ **done.** [Recover](./recover.md); reaudited in [recover-spec-review](./recover-spec-review.md). |
| [11](#11-step-monitor)      | [`step-monitor`](#11-step-monitor)           | ✅ **done.** Monitor lease, probes, node states, position sweep, writer reactions.           |
| [12](#12-step-third-node) | [`step-third-node`](#12-step-third-node)    | ✅ **done.** Third node joins by rendezvous, replacement after the delay, draining, `removed` state, ids never reused. R stays 1. |
| [13](#13-step-graph-copies) | [`step-graph-copies`](#13-step-graph-copies) | ✅ **done.** Three graph copies, ack 2 of 3, quorum takeover, graph `lost`.               |
| [14](#14-step-backup)     | [`step-backup`](#14-step-backup)            | **pending.** Log archive, nightly export, point-in-time restore, graph `rebuild`.            |
| [15](#15-step-split)      | [`step-split`](#15-step-split)              | **pending.** Split by doubling, epoch rebuild, trigger, cap.                                 |
| [16](#16-step-security-audit) | [`step-security-audit`](#16-step-security-audit) | **pending.** One `deep` run over the shipped writer. Separate runs for the archive, the split, and deploy. |




## Steps

[Steps summary](#steps-summary). Do them in order. A step is not started until its `dependsOn` steps are done. [M4](../../M4/README.md) is closed and does not gate step 7. Test scenarios under each step are the accept rules. Encode them as tests where the How line names a command; do not invent extra scenarios.

Fault injection in live tests: `docker stop`, `docker start`, `docker pause` (a copy that does not answer), volume removal, and the layer’s `fault` cargo feature (drop one copy’s connection, stop the writer after the k-th copy commits, commit on one copy only, fail the body on one copy). The `fault` feature is off in every non-test build.

<a id="1-step-recon"></a>

### 1. step-recon

[Back to overall summary](#steps-summary). Steps: **1** · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                                  |
| ------------- | ---------------------------------------------------------------- |
| **n**         | 1                                                                |
| **id**        | `step-recon`                                                     |
| **title**     | Pin the image, search schema only, HA default                    |
| **dependsOn** | (none)                                                           |
| **kind**      | implement                                                        |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`)          |


#### Work

- Pin image `surrealdb/surrealdb:v2.7.0` (channel `v2`). Rust client `surrealdb` `2.7.0` in `crates/venus-graph`, `default-features = false`, features `protocol-ws` and `rustls` only. Do not enable `kv-rocksdb`.
- Record that a search node is that full server and only the [search schema](./README.md#schema). Search nodes do not create namespace `graph`. No graph namespace on its volume.
- Record dev shape P=2, R=1, two nodes, and the HA default: three nodes, `replica_count` stays 1 ([README](./README.md#high-availability)).
- Record flush `jobs` (`workspace_id` primary key, `reason` `idle` | `flush` | `lease`). `graph_jobs` is step 7.



#### Do not

- Add a full-text index to the graph schema.
- Set `replica_count = 2` as the default.
- Change Flush.



#### Test scenarios


| Name       | Pass                                                                                          |
| ---------- | --------------------------------------------------------------------------------------------- |
| Binary     | This plan says search nodes use `surrealdb/surrealdb:v2` and do not create namespace `graph`. |
| HA default | This plan’s exit 7 is three nodes and `replica_count = 1`, not `replica_count = 2`.           |
| Queue split | `jobs.workspace_id` is the primary key. `reason` is `idle`, `flush`, or `lease`. No `graph_jobs` table. |
| Copies     | [scale.md](../scale.md), the README cluster, and steps 4–14 describe equal copies in replica sets: rendezvous placement, `fence`, `lsn`, `applied_lsn`, `_repl_log` catch-up from another copy of the same set. Search acks on one copy, the graph on two. None of them names a leader copy or a promotion. |
| Coverage   | Every name in [scale.md — defaults](../scale.md#defaults) appears in steps 4–14. No non-goal defers hedging, `min_lsn`, splits, or backups. |


- **How:** `cargo test -p venus-graph --test recon`. Fail if the client enables `kv-rocksdb`, if exit 7 sets `replica_count = 2`, if flush `jobs` is not keyed by `workspace_id`, if the design or steps 4–14 bring back a leader copy, or if a designed default has no step.




<a id="2-step-compose"></a>

### 2. step-compose

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · **2** · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 2                                                       |
| **id**        | `step-compose`                                          |
| **title**     | Compose graph and two search nodes                      |
| **dependsOn** | `step-recon`                                            |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- Profile `graph`.
- `surreal-graph`: `127.0.0.1:28730`, volume `surreal-graph-data`, `rocksdb:/data/graph.db`, `mem_limit` 1g, `SURREAL_ROCKSDB_BLOCK_CACHE_SIZE` 64 MB.
- `surreal-search-0`: `127.0.0.1:28731`, volume `surreal-search-0-data`, `rocksdb:/data/search.db`, same cap and cache.
- `surreal-search-1`: `127.0.0.1:28732`, volume `surreal-search-1-data`, same command and cap.
- User and pass from Compose env. Healthcheck per port. `pids_limit` and dropped capabilities, same posture as `hub`. Each node runs as the image user 65532, not root. A one-shot `surreal-*-init` service (busybox, `CHOWN` only, no network) gives that node’s `/data` to 65532 before it starts; files already owned by 65532 are left alone.
- **After the audit (2026-12-21; audit D18).** Each of the six SurrealDB services starts with `--strict`, so a read of a missing database answers `The database '…' does not exist` and the router fails over. The `-init` services and a copy's build create the database before any statement names it. The compose change is [audit M33](./scale-audit.md#m33-the-compose-nodes-run-without-strict-mode-and-a-read-of-a-dropped-database-answers-empty).



#### Do not

- Start these on the default Compose path.
- Publish `0.0.0.0`.
- Share one volume between search nodes.
- Size the cache from the host’s RAM.



#### Test scenarios


| Name             | Pass                                                                    |
| ---------------- | ----------------------------------------------------------------------- |
| Profile off      | `docker compose up` without `--profile graph` starts none of the three. |
| Three processes  | With the profile, :28730, :28731, and :28732 are healthy, 1g each. Each runs as 65532, and its `-init` service exited 0.         |
| Independent disk | A row on :28731 survives a recreate of :28732.                            |


- **How:** `cargo test -p venus-graph --test compose`. Fail if default `docker compose config --services` lists a surreal service, if a host port is `0.0.0.0`, or if :28731 and :28732 share a volume.




<a id="3-step-schema"></a>

### 3. step-schema

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · **3** · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 3                                                       |
| **id**        | `step-schema`                                           |
| **title**     | Graph schema, search schema, allocation rows            |
| **dependsOn** | `step-compose`                                          |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- Crate `crates/venus-graph`. The [store.md](../store.md#schema) graph schema goes to :28730 only, and the [search schema](./README.md#schema) to :28731 and :28732. Idempotent. Since step 6 both reach a copy only through the layout: `ensure` creates the database and the `schema` hook returns the statements. Venus has no other DDL path.
- Allocation. Step 3 first seeded `search_cluster` and four `search_allocation` rows. Since step 6, `migrate_allocation` carries them into the layout and drops the step 3 tables: the fixture wiki gets one `layout_db` row (`shard_count = 2`, `replica_count = 1`, `shard_ack = 1`) and `repl_copy` rows. Commit set `graph:{ws}` has one copy, on node 0 (:28730). Each shard set `search:{ws}:1:{shard}` has copies on nodes 1 and 2 (:28731, :28732).
- `page.search_sha` and `page.search_error` live on the graph `page` table.
- The graph migrator refuses a `SEARCH` index. Search migrator does not create `links_to`.



#### Do not

- Create namespace `graph` on a search node.
- Open these sockets from `venus-hub` or `apps/web`.



#### Test scenarios


| Name                | Pass                                                                      |
| ------------------- | ------------------------------------------------------------------------- |
| Graph has no index  | Open a fixture-shaped wiki through the layout twice. Its graph database on :28730 has `links_to` and no full-text index. |
| Search has no graph | Each of that wiki’s shard databases on :28731 and :28732 has `heading_text` and `mention_text` and no `links_to`. Neither node has namespace `graph`. |
| Allocation          | The `layout_db` row and `repl_copy` rows above. `search_node`, `search_allocation`, and `search_cluster` are gone. A second migrate leaves the layout unchanged. |


- **How:** `cargo test -p venus-graph --test schema`. Fail if :28730 has a `SEARCH` index, if a search node has `links_to` or namespace `graph`, if a second migrate changes the layout, or if Venus writes DDL to a copy outside the `schema` hook.




<a id="4-step-repl-core"></a>

### 4. step-repl-core

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · **4** · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 4                                                       |
| **id**        | `step-repl-core`                                        |
| **title**     | Replication layer core                                  |
| **dependsOn** | `step-schema`                                           |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- New crate `crates/surrealastic` ([scale.md — the replication layer](../scale.md#the-replication-layer)). No Venus types: no page, doc, or shard rule. Dependencies: `surrealdb` 2.7.0 (`protocol-ws`, `rustls`), `sqlx` (Postgres), `tokio`, `xxhash-rust` (xxh3). API: `claim(set) → Writer`, `writer.write(set, body, tag) → lsn`, `read(set, query, min_lsn)`, hooks `rebuild(set)` and `lost(set, tags)` as a trait the owner implements. Layout is step 5, in this same crate.
- Postgres migration owned by the layer, called from `venus-graph` migrate ([scale.md — Postgres tables](../scale.md#postgres-tables)): `repl_lease`, `repl_node`, `repl_set`, `repl_copy`. Idempotent. Every change to `repl_node`, `repl_set`, or `repl_copy` sends `NOTIFY repl_map`.
- Lease: the one-statement claim or renew from scale.md, 10 s, renewed every 3 s. No row returned means another holder. A writer that fails to renew stops sending before `lease_until`.
- `ensure(set)` on each copy: creates the database and `_repl` / `_repl_log` ([scale.md — the log](../scale.md#the-log)). `_repl_log` ids are integers.
- Guarded write ([scale.md](../scale.md#guarded-write)): one SurrealQL transaction per entry with the five checks, the body, the `_repl_log` `UPSERT`, and the `_repl:state` update. Replies `ok`, `already`, `fenced`, `gap at N`, `divergent`, each with the copy’s `applied_lsn` and `applied_fence`. Amended 2026-12-06 (audit D2): `already` also requires the log row's `digest`, a new `_repl_log` field; another body at the same `(lsn, fence)` is `divergent`, never a silent `already` ([scale.md — guarded write](../scale.md#guarded-write); code: [audit C1](./scale-audit.md#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), [H5](./scale-audit.md#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist)).
- Body rule: bodies are built from `upsert(id, content)`, `delete(id)`, `delete_range(table, from, to)`, and `insert_relation(id, in, out, content)`, with parameters bound. Raw SurrealQL is refused if it contains `rand::`, `time::now`, `CREATE` without an id, `+=`, or `-=`. `at` and any time value are parameters filled once by the writer.
- Writer: one queue per set. On claim, the head is the highest `applied_lsn` among reachable copies (full takeover in step 10, including the fence write before any new data entry). Entry `n` is `head + 1`, `prev = n − 1`, `prev_fence` = fence of the head entry.
- Fan-out ([scale.md — write path](../scale.md#write-path)): every `in_sync` copy of the set in parallel. One entry in flight per copy, in `lsn` order. The call returns when `ack` copies answered `ok` or `already`. The other copies keep their entry in flight. A copy that replies `gap`, times out, or falls `REPL_LAG_MAX` behind becomes `lagging` and leaves the live stream. `fenced` stops this writer. `repl_copy` is written only when a copy changes state. An lsn that committed on fewer copies than `ack`, and an empty row for an lsn nobody committed, are step 10.
- Connections: one WebSocket per node per process, signed in once, requests multiplexed. `wss://` URLs use `rustls` with the configured CA. No compression. Amended 2026-12-06 (audit D4, taken by hand): live entries alone on the gated connection; catch-up range reads, refill and `_layout_commit` pages, retention, the row check, and router reads on a per-node pool of maintenance connections; a lane's timeout starts at the send ([scale.md — protocol](../scale.md#protocol); code: [audit H10](./scale-audit.md#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads)).
- Placement ([scale.md — placement](../scale.md#placement)): a pure function `homes(set_id, copies, members)` with xxh3 rendezvous, `weight`, the zone rule, `node_id` tie-break, `down` nodes still members, `draining` nodes not. Fewer zones than `copies` returns fewer homes.
- Health per set from `repl_copy` and `repl_node`: green, yellow, red ([scale.md — failure detection](../scale.md#failure-detection)).
- Every default from [scale.md — defaults](../scale.md#defaults) is read from the environment with that name.
- Live tests use scratch sets in namespace `search`, database `repl_t_{uuid}`, on :28731 and :28732, and drop them at the end.



#### Do not

- Import a type from `venus-graph`.
- Send a write without `lsn`, `prev`, and `fence`.
- Send more than one entry in flight to a copy, or a live entry to a `lagging` copy.
- Use a string id or a field scan for `_repl_log`.
- Read or write Postgres per entry.
- Use `hash % N` for copies.



#### Test scenarios


| Name          | Pass                                                                                                                                  |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| Placement     | For N = 1…10 and copies = 1…3: homes are distinct zones, stable across runs, and the same for any order of `members`. Adding a node moves only the sets whose homes now include it, about `copies / N` of them. Removing one moves only its own copies. |
| Weight        | Over 10 000 sets, a node with weight 2 holds 1.8–2.2× the copies of a weight-1 node.                                                  |
| Zones         | Two nodes in one zone and copies = 2: one home is in that zone, never two. One zone in the pool: one home, set yellow.                |
| Draining      | A `draining` node is never a home. A `down` node still is.                                                                            |
| Body rule     | `rand::uuid()`, `time::now()`, `CREATE t`, `x += 1`, and `x -= 1` are refused before anything is sent. Builder bodies pass.           |
| Lease         | Two claimants: one gets a row, the other gets none. After `lease_until`, the second claims with `fence + 1`. Renewing keeps the fence.|
| Renew lost    | The writer’s Postgres connection is cut. No entry is sent after its `lease_until`.                                                    |
| Fenced        | A second claimant takes the lease. An entry with the old fence is refused `fenced` by every copy, and the old writer stops.          |
| Gap           | An entry whose `prev` is past a copy’s `applied_lsn` is refused with `gap at N`, and nothing is written.                             |
| Already       | Sending the last entry again returns `already` and leaves one log row.                                                                |
| Divergent     | A copy whose `applied_lsn > prev`, or whose `applied_fence ≠ prev_fence`, refuses with `divergent`. Nothing is written.              |
| Atomic        | A body that fails mid-way leaves no data, no log row, and `_repl:state` unchanged.                                                    |
| Range read    | `_repl_log:98..=101` returns 98, 99, 100, 101 in that order. `EXPLAIN` shows a range read, not a table scan.                          |
| Ack policy    | Two copies, `ack` 1: with :28732 paused, a write returns after :28731 commits. `ack` 2: the same write is not acked until :28732 resumes.|
| One copy down | Stop :28732, then write with `ack` 1. :28731 has the entry. The copy on :28732 is `lagging`. Yellow.                                     |
| Late timeout  | Pause :28732, then write with `ack` 1. The write returns with that copy `in_sync`. When its send times out, it is `lagging`. Yellow. |
| One in flight | 200 writes in a burst: never two entries in flight to one copy. The count is per copy (one set on one node) and includes catch-up sends. Every copy applies them in `lsn` order.                              |
| Lag max       | Pause :28732 while writing 100 entries. It becomes `lagging` at `REPL_LAG_MAX`. Writes to :28731 do not wait for it.                    |
| Quiet map     | 100 writes with every copy in sync change no `repl_copy` row.                                                                         |
| TLS           | A SurrealDB container started with `--web-crt` / `--web-key` from a test CA: `wss://` with that CA connects; without it, it is refused. |


- **How:** `cargo test -p surrealastic` (pure placement, body rule) and `cargo test -p surrealastic --test live --features fault` with profile `graph` up. Fail if a scenario writes to a copy outside a guarded transaction.




<a id="5-step-layout"></a>

### 5. step-layout

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · **5** · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 5                                                       |
| **id**        | `step-layout`                                           |
| **title**     | Layout: commit set, shard key, apply, refill           |
| **dependsOn** | `step-repl-core`                                        |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- Layout in `crates/surrealastic` ([scale.md — the layout](../scale.md#the-layout)). No Venus types: no page, doc, or field hash. Same crate as replication.
- A database is one commit set plus its shard sets. Postgres table `layout_db`: `db_id`, `commit_set`, `epoch`, `shard_count`, `shard_count_next`, `replica_count`, `shard_ack`. Shard set id `{db_id}:{epoch}:{shard}`. Idempotent. A change sends `NOTIFY repl_map`.
- API ([scale.md — the layout](../scale.md#the-layout)): `write(db, commit_body, items) → commit`, `read(db, query, min_commit?) → rows, partial`, `lag(db)`. An item is `key` (i64), `item` (the owner’s stable id), `tag`, `rids` (record ids it writes on a shard), `body`, and `delete`. `commit` is the commit set’s `lsn`. `tag` and `item` are stored and not interpreted.
- Item table ([scale.md — item table](../scale.md#item-table)): the commit entry carries the `_layout_item` upsert (or delete) of each item, id = `key`, in the same transaction as `commit_body`. A row whose `item` differs throws `key collision` and the whole entry rolls back.
- Shard cursor ([scale.md — shard cursor](../scale.md#shard-cursor)): every shard entry sets `_layout:cursor.commit` in its own transaction. `lag(db)` is commit head minus cursor per shard. `read` with `min_commit` skips a copy whose cursor is lower and lists the shard in `partial` with reason `behind` when no copy qualifies. A read uses memory only: each shard set’s copies are loaded at open and copy state comes from the writer, with no Postgres query and no TCP probe per read. An in-sync copy that does not answer within `SEARCH_SHARD_TIMEOUT_MS` fails over, and the shard is listed with reason `timeout`.
- Schema ([scale.md — schema](../scale.md#schema)): the hook `schema(set) → statements`. `ensure` applies it to every new copy before the first entry or import. `Layout::open` claims the commit set’s lease first and runs `ensure` only after, so a process without the lease writes nothing, not even idempotent DDL. A schema change is one guarded entry of `define` ops; the `define` body op accepts only `DEFINE` and `REMOVE` statements. This extends step 4’s `ensure` and body ops; step 4’s tests keep passing unchanged.
- `write` returns when the commit set has acked. It then applies each item to shard `key % shard_count`. While `shard_count_next` is set, it also applies the item to `key % shard_count_next`. Every shard gets an entry for that commit, including one with no items, and that entry sets `_layout:cursor`. Packs stay within `REPL_ENTRY_DOCS` and `REPL_ENTRY_BYTES`. A delete item removes its `rids` on the shard and its `_layout_item` row. Each shard keeps `_layout_rids:{key}`, the record ids it last wrote for that item; a shard entry first deletes the ids the previous version wrote and this one does not, and a delete item removes both lists and that row. The lookup is by key on the shard’s own data inside the guarded entry, so live apply, queued apply, refill, and replay give the same rows. The commit entry also writes `_layout_commit:{lsn}` so the delete remains after the item row is gone. Amended 2026-12-13 (audit D7): that row’s `items` are `{ key, item, tag, rids, delete }` without `body`; a refill or a replay reads the body from the commit’s `_repl_log` row, and a log trim must not pass the oldest `_layout_commit` row ([scale.md — item table](../scale.md#item-table)). Amended 2026-12-06 (audit D3): a job over one entry fans out each chunk as it commits, cut at item boundaries, so a later chunk that fails leaves the shards behind, never missing an acked one ([scale.md — write path](../scale.md#write-path); code: [audit H8](./scale-audit.md#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)).
- A shard copy that gaps, times out, or falls behind is `lagging` and is caught up by surrealastic replication. The write result does not name a shard.
- The write path reads only memory: no dial, no reconnect, no Postgres read. A copy the last probe found down leaves the live stream there. A copy that is only behind, or that the probe has not seen recover, is caught up by the probe timer, never by a write. One slow copy does not delay a write that the other copy acks.
- A copy whose node answers its probe but whose recovery fails (for example a guard reply during catch-up) is retried with backoff: the probe interval, doubled on each failure in a row, at most 60 s. Success clears the backoff. An explicit `catch_up` tries at once. A copy that rejects a body another copy committed is not retried at all: since [recover.md step 3](./recover.md#3-occupied-lsn) it is `refused` (no resend, no catch-up, no reads), the copy that took the entry is never rolled back, and steps [7](./recover.md#7-divergence) and [8](./recover.md#8-shard-repair) repair it. The set is yellow until then.
- A shard with no acking copy keeps that commit queued, behind earlier queued commits, in commit order. When a copy is up, the layout applies them. A new commit for a shard that still has queued commits applies only after them: the write drains that shard’s queue first, under the same lock as the pump, so a copy revived between pump ticks never gets commit n+1 before n. The commit set is not written again. On start, the layout rebuilds the queue from `_layout_commit` after each shard’s cursor, read as `_layout_commit:{from}..={to}` key ranges of `REPL_CATCHUP_BATCH` lsns. A copy is `in_sync` only once replay has reached the head. Refill refuses a database whose `applied_lsn` is already past 0. Amended 2026-12-06 (audit D6): a shard entry every copy refuses is not retried; it is parked on that shard with the reason, the set is yellow, and later commits keep applying ([scale.md — write path](../scale.md#write-path); code: [audit M7](./scale-audit.md#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)).
- A shard with no copy left is refilled ([scale.md — refill](../scale.md#refill)): note commit head `L0`, create empty copies with the schema, range-read `_layout_item` in `REPL_CATCHUP_BATCH` pages by key (each page starts at the key after the last one read, never by offset), write the items that land on the shard within the entry limits (last entry sets the cursor to `L0`), then apply commits after `L0`. A sibling shard is not a source. The owner hook is not called.
- The caller is told the write failed only when the commit set cannot ack.
- Live tests use a scratch commit set on :28730 (ack 1) and shard copies on :28731 and :28732 (ack 1), `shard_count = 2`, and drop the databases at the end.


#### Do not

- Import a type from `venus-graph`.
- Hash a record field. The key arrives on the item.
- Return a per-shard error to the caller.
- Refill a shard from a sibling shard, by replaying the commit log from 1, or into a database that still has rows.
- Call `rebuild` or `lost` for a shard set.
- Write DDL outside `ensure` or a guarded `define` entry.
- Keep the shard cursor in memory or Postgres only.


#### Test scenarios


| Name           | Pass                                                                                                                                  |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| Modulo         | Keys 0..9 with `shard_count` 2 land on `key % 2`. Item order does not change the shard.                                              |
| Commit returns | Pause both copies of shard 1. A write that touches shard 0 and shard 1 returns after the commit set acks. Shard 0 has its items. Shard 1 is queued. |
| Queued apply   | Start shard 1’s copies. The queued commit appears there without a second write. The commit set has one entry.                        |
| Queue order    | Pause shard 1, make three writes that touch it, start it. The three commits apply in commit order; the cursor ends at the third.   |
| Queue order under revive | Hold the pump. Pause both search nodes, write commit A on key 1, resume, and wait until shard 1’s copies are `in_sync` with A still queued. Write commit B on key 1, release the pump. On both copies the row holds B’s body and the cursor is B. |
| Write path does not dial | With the probe timer off, 50 writes across both shards open no new connection and change no `repl_copy` row. Then pause :28732: 10 more writes each return within 2 s on :28731, and still no connection is opened. |
| Refused shard copy | :28732’s shard database asserts a field the next body breaks. The write acks on :28731, and :28732’s copy is `refused`. Over 3 s at a 200 ms probe, and on an explicit `catch_up`, it is sent nothing; later writes ack on :28731; the set is yellow. Its repair is recover.md step 8. |
| One copy down  | Pause :28732, then write. The copy on :28731 has the item. The copy on :28732 is `lagging`. The result is one commit.                   |
| Item table     | After a write, `_layout_item:{key}` on the commit set holds `item`, `tag`, `rids`, `body`, and `commit`. Same transaction: a failed commit entry leaves no item row. |
| Key collision  | A second item with the same `key` and a different `item` fails the write with `key collision`. Nothing is applied; the commit set has no new entry. |
| Delete item    | A delete item removes its `rids` on the shard and its `_layout_item` row.                                                           |
| Cursor         | Each shard’s `_layout:cursor.commit` equals the last commit applied there, written in the same transaction as the entry. `lag(db)` is 0 per shard after apply, above 0 while queued. |
| Fresh read     | With shard 1 paused, `read(min_commit = last)` lists shard 1 in `partial` with reason `behind`; after start, the same read is complete. |
| Read timeout   | Both search nodes paused while their copies are still `in_sync`: a read lists each shard with reason `timeout` within the shard timeout per copy, not `behind`. Once they answer, the same read is complete. |
| Schema         | A new copy has the hook’s schema before its first entry. A schema change is one `define` entry and reaches every copy, also one that was down. A `define` with a non-DDL statement is refused. |
| Lease before schema | A second process opens the same layout while the first holds the lease. It fails with `lease is held`, its `schema` hook is never called, and no copy gets its DDL. |
| Empty shard    | Wipe both copies of shard 0. The layout refills it from `_layout_item` (keys with `key % 2 = 0`), then applies commits after `L0`. Shard 1 is not read. The owner hook is not called. |
| Refill tail    | Hold the pump and hold the refill right after it reads `L0`; write a commit that changes a key on shard 0; release. Both copies end with that commit’s body and cursor, which only the refill’s “apply the commits after `L0`” pass can bring. |
| One in flight with catch-up | Writes run without pause while :28732 is paused, resumes, and is caught up. No copy ever has two entries in flight, lane and catch-up sends counted together. Passes since [recover.md step 1](./recover.md#1-catch-up) put catch-up on the lane. |
| Dual           | With `shard_count_next = 4`, an item is applied to `key % 2` and to `key % 4`.                                                       |
| Entry limit    | 300 items in one shard become two entries of at most 256, each under 4 MiB.                                                          |
| Paged reads    | With `REPL_CATCHUP_BATCH` = 2: a refill of shard 0 from 9 items has every even key and no odd one, and a layout reopened with 5 queued commits applies all of them, ending at the last commit’s body and cursor. |
| No field hash  | The crate source has no `doc_id` and no `sha256`.                                                                                    |


- **How:** `cargo test -p surrealastic --test layout` and `cargo test -p surrealastic --test layout_live --features fault` with profile `graph` up. The `fault` feature holds the pump for Queue order under revive. Fail if a write result names a shard, if a shard refill reads a sibling shard, or if a refill reads `_repl_log` below `L0`, or if `layout.rs` reads `_layout_item` or `_layout_commit` by offset or whole-table scan.



<a id="6-step-project"></a>

### 6. step-project

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · **6** · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 6                                                       |
| **id**        | `step-project`                                          |
| **title**     | Venus bodies on the layout; one write per job           |
| **dependsOn** | `step-layout`                                           |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- `venus-graph` migrate: run the layout migration; migrate step 3’s `search_cluster` rows into `layout_db` (`shard_count`, `replica_count` carried over), then drop `search_node`, `search_allocation`, and `search_cluster`. A second migrate is a no-op. A new wiki gets `shard_count = 1`. Seed `layout_db` for the fixture wiki: `shard_count = 2`, `replica_count = 1`; commit set `graph:{ws}` with copies 1, `ack` 1; shard copies 2, `shard_ack` 1; nodes 0 (graph), 1 and 2 (search); homes from placement. Step 3’s allocation test moves to this shape.
- Graph schema ([store.md](../store.md#schema)) gains `page.hkey`. Still no `SEARCH` index. The commit set gets `_repl`, `_layout_item` tables through `ensure`.
- Search schema ([README](./README.md#schema)) moves to one database per shard copy, `⟨{workspace_id}_{epoch}_{shard}⟩`. The layout creates each database on its homes. Venus returns the graph and search statements from the `schema(set)` hook; `ensure` applies them. Venus does not run DDL on a copy itself.
- `hkey(doc_id)` exactly as [scale.md — shards](../scale.md#shards). The item `key` is that `hkey`. Venus does not compute the shard.
- One job calls `layout.write` once ([scale.md — write path](../scale.md#write-path)):
  1. `commit_body`: that job’s pages (with `hkey`), headings, mentions, and outbound edges, replacing that doc’s rows. The doc’s previous headings, their mentions, and the edges are deleted first by traversal from `page:{doc}`, so a heading the doc no longer has is removed.
  2. One item per doc: `key = hkey`, `item = doc_id`, `tag` the job id, `rids` the doc’s search record ids, `body` that doc’s search rows (delete on its id range, then upsert), each row carrying the page’s `indexed_sha`. A removed doc is a `delete` item.
  3. The call returns the graph commit. Not acked: the job stays pending, and nothing is applied to a shard. Venus does not set `search_error` and does not stamp `search_sha` from a shard ack.
- Hooks only on the commit set: `rebuild` and `lost`. Search shards are the layout’s. Step 10 and step 13 call the graph hooks.
- Two fixture docs, chosen so `hkey % 2` differs. Each: one heading with `body`, one `mention` kind `uuid`. No file read. A bulk fixture of 300 small docs for the entry limit.
- Binary `venus-graph serve`: runs migrate, then holds the writer lease and the layout for each workspace in `VENUS_GRAPH_WORKSPACES`. Steps 7, 8, and 10 add the claim loop, the router, and the monitor to it.



#### Do not

- Parse `wiki/`.
- Write a replicated database outside surrealastic.
- Group items by shard, or retry a shard from the owner.
- Roll back graph rows because a search copy failed.
- Write the graph commit again to retry a search shard.
- Delete a document’s rows with a field scan.



#### Test scenarios


| Name             | Pass                                                                                                                         |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| Hkey             | Fixed `doc_id`s give fixed `hkey`s (vectors in the test), all non-negative, and `hkey % 2` puts the two fixtures on different shards. |
| New wiki         | A second workspace gets `shard_count = 1` and one search set. `serve` for a workspace with no layout row creates it that way.                                                                |
| Migrate          | Step 3’s `search_cluster` (`shard_count 2`, `replica_count 1`) becomes the fixture wiki’s `layout_db` row with the same values. The step 3 tables are gone. A second migrate changes nothing. |
| Schema hook      | A new shard copy has the search schema and the commit set has the graph schema before their first entry, with no DDL from Venus outside the hook. |
| Item             | `_layout_item:{hkey}` holds `item = doc_id` and the doc’s search `rids`. Removing a doc deletes its search rows and its item row. |
| Shrinking doc    | Project a doc with headings `h1, h2`, then with `h1` only. `heading:[doc, 'h2']` and its `contains` edge are gone on the graph, and `h2` is gone on both shard copies; `h1` stays. Then remove the doc: no row of it is left on the graph or either copy, and neither `_layout_item` nor `_layout_rids` holds its key. |
| Indexed sha      | Every search row’s `indexed_sha` equals its graph page’s `indexed_sha`, on every copy, after a second projection of doc 0 with a new sha. |
| Search lag       | With both search nodes stopped, `lag(db)` is above 0 for both shards; after start and apply it is 0. |
| Both copies      | Doc 0 and doc 1 are on both search nodes, each in its shard database. Copies of a set have the same `(applied_lsn, applied_fence)`. The shard cursor has reached the commit. Green. |
| Search node down | Stop :28732, then project. The write returns one commit. :28731 has both docs. The copies on :28732 are `lagging`. Yellow. `search_error` is unset. |
| All copies down  | Stop both search nodes. The write returns after the graph acks. Graph heading remains. The shard cursor is behind the commit. Red for search. `search_error` is unset. |
| Retry            | Start the search nodes again. The layout applies the queued commit. The graph log has one job entry, not two.                 |
| Entry limit      | 300 bulk docs in one shard become two entries of at most 256 docs, each under 4 MiB.                                         |
| Graph not acked  | Stop :28730, then project. Nothing is sent to search. The job stays pending. Through a claimed `graph_jobs` row: the failed run releases the claim, keeps `state = pending`, and records `attempts` and `last_error`; once the graph answers, the next claim runs it and the row is gone. A failure that would repeat (`key collision`, an invalid doc id) marks the row `failed` instead.                                                  |
| Serve            | `venus-graph serve` holds `writer:{ws}`; a second `serve` for the same workspace holds nothing and writes nothing.          |


- **How:** `cargo test -p venus-graph --test project` with profile `graph` up.




<a id="7-step-enqueue"></a>

### 7. step-enqueue

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · **7** · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                              |
| ------------- | ------------------------------------------------------------ |
| **n**         | 7                                                            |
| **id**        | `step-enqueue`                                               |
| **title**     | Enqueue `graph_jobs` after flush                             |
| **dependsOn** | `step-project`                                           |
| **kind**      | implement                                                    |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`)   |

#### Work

- Table `graph_jobs`: `workspace_id` primary key, `wiki_sha`, dirty doc ids, claim fields, `state` `pending` | `failed`. Hub does not insert or claim it.
- Sidecar, after git and `last_flushed` have committed: upsert `graph_jobs`. Coalesce a pending row. A failed upsert does not fail the flush.
- `venus-graph serve` claims with `SKIP LOCKED` while it holds lease `writer:{workspace_id}`, and runs the write path with that `fence`. The job id goes in the entry `tag`. No markdown parse yet: a claim with no fixture records the SHA and exits.



#### Do not

- Insert into flush `jobs`.
- Hold the pin cut.
- Start tree-sitter or the glossary scan.



#### Test scenarios


| Name            | Pass                                                                               |
| --------------- | ---------------------------------------------------------------------------------- |
| Row after flush | One `graph_jobs` row carries that `wiki_sha`. `last_flushed` matches.              |
| Cluster down    | Stop graph and both search nodes. Flush still commits. `graph_jobs` still upserts. |
| One claim       | Two workers: one holds the writer lease for that `workspace_id`. The other’s writes are fenced. |


- **How:** `cargo test -p venus-graph --test enqueue` with the sidecar and profile `graph` up.




<a id="8-step-query"></a>

### 8. step-query

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · **8** · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 8                                                       |
| **id**        | `step-query`                                            |
| **title**     | Router: merged search, hedging, failover, fresh reads   |
| **dependsOn** | `step-project`                                          |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

Layer `read` ([scale.md — read path](../scale.md#read-path)):

- Map: `repl_set`, `repl_node`, `repl_copy`, and `layout_db` in memory. Reload on `NOTIFY repl_map` and every 30 s. A failed reload keeps the old map. A dropped notify connection backs off and connects again. The last router drop stops that task.
- Pick: candidates are `in_sync` copies on `up` nodes, else `suspect`. Two at random; the one with fewer requests in flight; a tie goes to the lower recent latency.
- Hedge: per-copy p95 latency, floor `REPL_HEDGE_FLOOR_MS`. After it, send the same read to another candidate. First answer wins. One hedge per set per request. `REPL_SPECULATIVE=failover` skips that timer and sends the second copy only after an error. A hedge that fails ejects only that copy and leaves the first copy running.
- Fail over: a connection error or timeout tries the next candidate in the same request and ejects that node locally for 5 s. No Postgres write. A statement the database rejects is returned as that error, and the node stays eligible.
- Fresh read: with `min_lsn`, the read starts with the `_repl:state` check and throws `behind`; a copy that is behind fails over. On a shard set, `min_commit` checks `_layout:cursor.commit` the same way. A copy that answers and is short of it, or no in-sync copy, lists the shard in `partial` with reason `behind`. A copy that does not answer is `timeout`.

Venus search on it:

- `@@` with no doc reads every search set of the wiki’s current layout, started together: top `k + offset` by `search::score` per set. Arrivals are merged as they settle, then duplicate record ids are removed and the list is cut. Each set has its own `SEARCH_SHARD_TIMEOUT_MS`. A set that does not answer is listed in `partial` with reason `timeout`.
- `@@` that names a `doc_id` passes `key = hkey` and reads only the set `key % shard_count`. The layout names that set; Venus does not compute the shard number. The other sets are not dialed and are not listed in `partial`. During a split, reads stay on the current count, so that is the count used.
- A search after a job passes that job’s commit as `min_commit`. Packs report word search as lagging when the writer’s commit head is above a shard cursor it has applied. An unknown cursor, including a probe that did not answer, does not mark the pack lagging. The query does not read Postgres for that flag.
- Hydrate: one batched graph read within `SEARCH_HYDRATE_MS`. A hit whose graph row is gone is dropped. No graph answer: hits from search rows (title, `git_path`, heading text, `block_id`), marked `unverified`.
- `mention.norm` exact lookup reads the graph set only, through the plain index `mention_norm` (no table scan; not a `SEARCH` index). Packs read any in-sync graph copy, with `min_lsn` of the job that produced them.
- Library API only (`venus_graph::search`, `venus_graph::exact`), started inside `venus-graph serve`. `search` takes the layout as optional: a process without the writer lease still answers `@@`, and the pack’s lag flag is then unknown.



#### Do not

- Read from a `lagging`, `joining`, `refused`, or `failed` copy.
- Dial a search set that does not hold the doc when the caller passed a `doc_id`.
- Run `@@` on a graph node.
- Read Postgres per query.
- Serve the browser.



#### Test scenarios


| Name          | Pass                                                                                                                            |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| Merged words  | The query returns both fixture headings, one from each shard, no duplicates. :28730 has no `SEARCH` index.                      |
| One doc       | Pause the shard that does not hold doc 0. `@@` with that `doc_id` returns its heading and does not list the paused shard in `partial`. The same query without a `doc_id` lists that shard with reason `timeout`. |
| Exact         | `norm` on the graph finds the UUID while both search nodes are stopped.                                                        |
| Spread        | 1 000 reads of one set split between its two copies within 40–60%.                                                             |
| Failover      | Stop :28731. `@@` returns both docs from :28732 in the same request. No `repl_copy` or `repl_node` row changes.                  |
| Hedge         | Pause the copy the router picked. The answer comes from the other copy after about p95, not after the timeout. One hedge sent. |
| Fresh read    | A read with `min_lsn` of the last write never answers from a copy behind it; it fails over.                                    |
| Fresh words   | Pause :28732, project a new heading for doc 0, resume :28732 without catch-up done. `@@` with `min_commit` of that job never returns the old heading. A copy that answers and is short of that commit, or no in-sync copy, lists the shard with reason `behind`. A copy that does not answer lists `timeout`. |
| Partial       | Pause both copies of shard 1. Within 2 s, hits from shard 0 return and shard 1 is in `partial` with reason `timeout`. Two shards that do not answer still finish within one shard timeout. |
| Pack lag      | With shard 1 queued, a pack says word search lags; after apply it does not.                                                     |
| Graph down    | Stop :28730. `@@` returns both headings, marked `unverified`.                                                                   |
| Dropped hit   | Delete doc 0 on the graph only. Its search hit is not returned.                                                                |
| Postgres down | Close the router’s Postgres connection after the map loads. Reads keep answering from the cached map.                          |
| Without lease | `search` with no layout returns both fixture headings; the lag flag is unknown, not false. |
| Map reload    | Change a `repl_copy` row. The router sees it within 1 s by `NOTIFY`, and within 30 s with `NOTIFY` blocked.                     |


- **How:** `cargo test -p venus-graph --test query` with profile `graph` up.




<a id="9-step-heading-keys"></a>

### 9. step-heading-keys

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · **9** · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 9                                                       |
| **id**        | `step-heading-keys`                                     |
| **title**     | Heading record ids, hydrate by `rid`                    |
| **dependsOn** | `step-query`                                            |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

[Heading keys](./heading-keys.md). The record id is the hydrate key. Its parts belong to the table.

- A heading is `heading:[docId, blockId]` on the graph and on the search shard. The search item’s `rids` list that id. The fixture’s one heading keeps block id `h1`.
- `@@` returns `type::string(id) AS rid`. Hydrate reads those records from the graph in one batch, within `SEARCH_HYDRATE_MS`, and keeps the reply in a map keyed by `rid`.
- A heading copies `text`, `block_id`, and `level` from that record, and `title` and `git_path` from `page:⟨docId⟩`. The score stays from the search row.
- A hit is dropped only when its `rid` is missing. An empty page title stays on the hit.
- Mention and page ids are declared the same way (`mention:[docId, blockId, kind, start]`, `page:⟨docId⟩`). This step does not make `@@` return mentions. Adding a table declares its id and its field list. The map key stays `rid`.



#### Do not

- Key the hydrate map by `doc_id`.
- Drop a hit because `title` is null.
- Teach `surrealastic` `doc_id` or `block_id`.
- Change `hkey` or which shard a doc lands on.



#### Test scenarios


| Name            | Pass                                                                                                      |
| --------------- | --------------------------------------------------------------------------------------------------------- |
| Two headings    | One doc with block ids `h1` and `h2`. `@@` returns both texts, each with its own `block_id`.              |
| Missing heading | Delete one heading on the graph. That hit is gone. The other heading of the same doc remains.             |
| Empty title     | A page with an empty title still returns its heading.                                                     |
| One heading     | Each fixture doc still returns its one heading.                                                           |


- **How:** `cargo test -p venus-graph --test query` with profile `graph` up.




<a id="10-step-recover"></a>

### 10. step-recover

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · **10** · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 10                                                       |
| **id**        | `step-recover`                                          |
| **title**     | Catch-up, snapshot, takeover, divergence, retention     |
| **dependsOn** | `step-project`                                          |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`). [Recover](./recover.md). Reaudit: [recover-spec-review](./recover-spec-review.md). |


#### Work

[Recover](./recover.md). Nine steps, in order. Each step’s scenarios are its own tests. `REPL_CATCHUP_BATCH`, `REPL_MAX_BUILDS_PER_NODE`, `REPL_LOG_RETAIN`, and `REPL_LOG_RETAIN_SECS` keep the [scale.md defaults](../scale.md#defaults). A guarded write carries the entry’s own fence and the writer’s fence, so a takeover can fill a copy after it stored the new fence ([scale.md — guarded write](../scale.md#guarded-write)).

| # | Step | Adds |
| --- | --- | --- |
| 1 | [Catch-up](./recover.md#1-catch-up) | Move the existing catch-up onto the set’s queue and lane, read only `_repl_log`, start it on `gap at N`. |
| 2 | [Snapshot](./recover.md#2-snapshot) | Export, import, catch up from `L0`. |
| 3 | [Occupied lsn](./recover.md#3-occupied-lsn) | A short ack keeps its `lsn` until `ack` copies hold it. A copy that refuses a body another copy committed is `refused`. |
| 4 | [Hole](./recover.md#4-hole) | An `lsn` nobody committed, under a newer `lsn`, is an empty row tagged `hole`. |
| 5 | [Takeover](./recover.md#5-takeover) | Store the new fence, then choose the reference and fill the other copy. |
| 6 | [Journal storage](./recover.md#6-journal-storage) | Measure an append-only segment journal with segment prune against `_repl_log` in RocksDB. On a win, move every append-only replication journal to it. |
| 7 | [Divergence](./recover.md#7-divergence) | A divergent copy of a set that is not a shard is snapshotted from the reference. A `refused` copy is checked (version, schema), then rebuilt. Steps in [divergence.md](./divergence.md). |
| 8 | [Shard repair](./recover.md#8-shard-repair) | A divergent, `refused`, or missing shard copy is refilled from the commit set. A shard copy that is only behind is caught up. Queued commits apply in order. An acked shard entry whose only copy is gone is replayed from the commit set; `applied_lsn` is not rolled back. |
| 9 | [Retention](./recover.md#9-retention) | Trim what every copy has applied, and anything past `REPL_LOG_RETAIN` or `REPL_LOG_RETAIN_SECS`. |



#### Do not

- Let one copy connect to another.
- Refill a search shard from another shard, or catch a divergent shard copy up from its other copy’s `_repl_log`.
- Refill a shard copy that is only behind its other copy.
- Pick a lagging copy as the takeover reference while enough others answer, except on a search shard, where the highest applied tip in the read set is the reference even if Postgres still calls that copy `lagging`.
- Write a lower `applied_lsn` onto a copy that still holds a higher tip, or catch a remaining copy up from a copy that did not answer.
- Append a data entry on takeover before the new fence is stored on the read set.
- Allocate a new lsn while a body that committed on fewer copies than `ack` is still on a copy.
- Restore a copy that committed a body to `prev` because another copy refused it.
- Leave an lsn with no `_repl_log` row under an issued successor.
- Run catch-up and live writes for one set on different queues.
- Trim entries a reachable copy has not applied, unless they are past the retain limits.
- Trim a graph commit set's `_repl_log` from `venus-graph serve` before step 14 archives it. (Amended 2026-12-06, audit D9: `_layout_commit` on a graph commit set is trimmed by its own floor as on every commit set; only `_repl_log` waits for the archive. [scale.md — log retention](../scale.md#log-retention); code: [audit H14](./scale-audit.md#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed).)
- Move a copy to another node (step 12).



#### Test scenarios

Each row lives on its step in [recover.md](./recover.md). The step 10 suite is the command below. Run a step’s own How line while that step is in progress. The Venus `lost` and `rebuild` hooks are exercised by steps 13 and 14; here a recording owner on a scratch commit set checks the calls.

| Step | Scenarios |
| --- | --- |
| [1 Catch-up](./recover.md#1-catch-up) | Catch-up, Batch, Wiped log kept, One in flight with catch-up |
| [2 Snapshot](./recover.md#2-snapshot) | Wiped trimmed, Fuzzy export, Build cap |
| [3 Occupied lsn](./recover.md#3-occupied-lsn) | Occupied lsn, Refused copy |
| [4 Hole](./recover.md#4-hole) | Hole |
| [5 Takeover](./recover.md#5-takeover) | Fence first, Takeover |
| [6 Journal storage](./recover.md#6-journal-storage) | Journal baseline, Journal catch-up, Journal prune |
| [7 Divergence](./recover.md#7-divergence) | [divergence.md](./divergence.md): L0 before export, Empty database, State is L0, Source too low, Catch-up from L0, Behind is catch-up, Common point, Divergent tip, Extra row gone, Divergent, Not a shard, Lost before remove, Hole skipped, Plain owner, Version mismatch, Schema drift, Schema already matches, Rejected body, Rejected after rebuild |
| [8 Shard repair](./recover.md#8-shard-repair) | Shard divergent, Shard refused, Rebuild, Queued takeover, Acked copy gone, No catch-up source |
| [9 Retention](./recover.md#9-retention) | Retention, Retention cap, Refill after trim |

- **How:** `cargo test -p surrealastic --test recover --features fault` with profile `graph` up.




<a id="11-step-monitor"></a>

### 11. step-monitor

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · **11** · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 11                                                       |
| **id**        | `step-monitor`                                          |
| **title**     | Monitor, node states, writer reactions                  |
| **dependsOn** | `step-recover`                                          |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`). `surrealastic::Monitor`, started by `serve`. Open review items: [monitor-issues](./monitor-issues.md). |


#### Work

- Monitor ([scale.md — failure detection](../scale.md#failure-detection)) in `venus-graph serve`, under lease `monitor` (10 s, renewed every 3 s). Any `serve` process can take it over.
- Probe every `REPL_PROBE_MS`: `GET /health` plus a one-row read of `_repl:state` in one database on that node.
- States: `up` → `suspect` after 3 missed probes; `suspect` → `down` after `REPL_DOWN_MS`; any → `up` on the first good probe. `draining` is set by an operator and left alone. Each change writes `repl_node.state` and `state_at` and sends `NOTIFY repl_map`.
- Writers react: `down` → stop sending to that node’s copies, mark them `lagging`, start the replacement delay (used in step 12); `up` → catch up its lagging copies.
- Routers prefer copies not on `suspect` nodes.
- Position sweep: every 30 s the writer reads `_repl:state` of copies it has not written recently and updates `repl_copy.applied_lsn` when it changed.
- Shipped as `surrealastic::Monitor` (lease `monitor`, guarded node-state writes), the layout's `repl_map` listener (`down` → `lagging`, no entries or catch-up; `up` → probe round now; `Layout::down_for` for step 12), `Writer::sweep_positions` every `REPL_SWEEP_MS`, and `Cluster::pool_health`. `serve` keeps running without a writer lease so it can take `monitor` over.
- Review fixes: the monitor reads `_repl:state` on a socket of its own (2 s to dial, 400 ms to read), so slow maintenance reads on a healthy node do not make it miss probes. `serve` names its holder from `VENUS_GRAPH_HOLDER`, else host, pid, and start time, so two containers with pid 1 never share a lease. The sweep runs on its own task, skips copies on `down` nodes, and reads every copy at once. A copy wiped while silent at a claim is rebuilt from 1 even though the sweep stored a higher position (`recover`: `a_swept_position_does_not_stand_in_for_a_wiped_copy`).



#### Do not

- Let the monitor write data or copy state.
- Move a copy because a node is `suspect`.
- Run two monitors at once.



#### Test scenarios


| Name             | Pass                                                                                                         |
| ---------------- | ------------------------------------------------------------------------------------------------------------ |
| Monitor          | Stop :28732. It is `suspect` after about 3 s and `down` after 10 s, and its copies are `lagging`. Start it: `up`, then its copies catch up and are `in_sync`. |
| Suspect          | Pause :28732 for 5 s. It goes `suspect`, not `down`. Reads go to :28731. Nothing moves.                         |
| One monitor      | Two `serve` processes: one holds `monitor`. Stop it. The other takes the lease within 10 s and keeps probing.|
| Down skips       | While :28732 is `down`, writes ack on :28731 and send nothing to :28732.                                        |
| Sweep            | A copy not written for 30 s has its `repl_copy.applied_lsn` refreshed from its own `_repl:state`.           |
| Health           | Green with all up; yellow with :28732 down; red for search with both search nodes down; green again after restart. |


- **How:** `cargo test -p venus-graph --test monitor` with profile `graph` up. Before closing the step, also run `cargo test -p surrealastic --features fault --test live --test layout_live --test recover` and `cargo test -p venus-graph --test query`. They cover the writer's reaction to node states and the router. Flaky and weak tests are scheduled in [test-hardening](./test-hardening.md).




<a id="12-step-third-node"></a>

### 12. step-third-node

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · **12** · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 12                                                      |
| **id**        | `step-third-node`                                       |
| **title**     | Third search node joins; replacement; draining          |
| **dependsOn** | `step-monitor`                                          |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`). Placement in each layout (`REPL_PLACE`), `Cluster::join_node`, `drain_node`, `remove_node`. |


#### Work

- Service `surreal-search-2`: `127.0.0.1:28733`, its own volume, same image, cap, and search schema. Node 3, zone 3. `shard_count` and `replica_count` stay 2 and 1.
- Migration in `crates/surrealastic` (additive to step 4’s tables): sequence `repl_node_seq`, and `removed` added to the `repl_node.state` check. Placement members exclude `draining` and `removed`. Step 4’s placement tests keep passing unchanged.
- Join ([scale.md — replacement and join](../scale.md#replacement-and-join)): insert `repl_node` 3 with its id from `repl_node_seq` (an id that has a row is refused), pool `search`, `NOTIFY repl_map`. Each writer recomputes rendezvous homes. Where node 3 is now a home, a `joining` copy is filled by snapshot from an in-sync copy plus catch-up and becomes `in_sync`. Only then is the copy that dropped out removed and its database dropped.
- Replacement: a node `down` past `REPL_REALLOCATE_DELAY_MS` gets, for each of its sets, a `joining` copy on the next ranked node that is not `down`, not draining, and in an unused zone, filled by snapshot and catch-up. When the original home is back and `in_sync`, the replacement is removed. When an operator sets the dead node `removed`, the replacement is already the next home and stays.
- Draining: an operator sets `draining`. Each set with a copy there gets a copy on its next home, then the draining copy is removed. When the node holds nothing, its state becomes `removed`; the row stays.
- Shipped as `Layout::place_set` (wanted = rendezvous homes plus one replacement per home `down` past the delay; add `joining` copies filled by catch-up; remove unwanted copies only when every wanted, non-replaced node is `in_sync`), `Writer::add_copy` and `remove_copy`, `store::join_node` (skips ids that have a row), `add_node` (refuses them), the monitor's draining → `removed`, and compose service `surreal-search-2`. `REPL_PLACE` (default on) lets tests that place copies by hand (`layout_live`, `recover`) turn it off.
- **After the audit (2026-12-06; [scale-audit.md](./scale-audit.md)).** Decisions taken and written into scale.md, code still to change: a drain never takes a set below `copies` `in_sync` copies (D12, [H17](./scale-audit.md#h17-draining-below-copies-zones-silently-shrinks-redundancy)); a layout whose writer lost the lease stops, its placement and probe writes are fenced on `repl_lease`, and `serve` drops it and re-claims (D10, [C3](./scale-audit.md#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease), [H9](./scale-audit.md#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)); a shard entry every copy refuses is parked (D6, [M7](./scale-audit.md#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)). Taken 2026-12-13 (audit D13): a `joining` copy is filled by snapshot whenever the source is past 0, then catch-up of the tail; an empty copy that is not `joining` replays from 1 only while the source is at most `REPL_CATCHUP_BATCH` ahead. The code still replays from 1 while lsn 1 is retained ([H18](./scale-audit.md#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)).



#### Do not

- Change `shard_count` or rehash `doc_id`s.
- Set `replica_count` to 2.
- Put two copies of one shard on one node.
- Let search nodes connect to each other.
- Remove a copy before its successor is `in_sync`.
- Move copies when a node is `down` for less than the delay.
- Delete a `repl_node` row or reuse a `node_id`.



#### Test scenarios


| Name             | Pass                                                                                                                       |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Third node       | :28733 is healthy and has the search schema. `layout_db.replica_count` is still 1.                                          |
| Join moves few   | The copies that moved are exactly the rendezvous difference between two and three nodes. No other copy is rewritten.      |
| Restart in delay | Stop and start a search node inside the delay. No new copy is placed. Its copies catch up.                                 |
| Re-replicate     | With a search node stopped past the delay, each shard has two `in_sync` copies on the other two nodes. Green.              |
| Back home        | Start that node again. Its copies catch up, then the replacements are removed. Homes match rendezvous again.               |
| Remove dead node | With a node stopped past the delay and its replacements `in_sync`, set it `removed`. No copy moves; the replacements stay as homes. |
| Draining         | Drain a search node. Every set keeps two `in_sync` copies throughout. The node ends with no copies and state `removed`.     |
| No id reuse      | After a node is `removed`, the next join gets a new `node_id` from `repl_node_seq`; inserting the removed id is refused.     |
| No rehash        | The same fixture `doc_id` still maps to the same shard number.                                                             |


- **How:** `cargo test -p venus-graph --test third_node` with profile `graph` up and `REPL_REALLOCATE_DELAY_MS` set low.




<a id="13-step-graph-copies"></a>

### 13. step-graph-copies

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · **13** · [14](#14-step-backup) · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 13                                                      |
| **id**        | `step-graph-copies`                                     |
| **title**     | Three graph copies, ack 2 of 3                          |
| **dependsOn** | `step-monitor`                                          |
| **kind**      | implement                                               |
| **status**    | **done** ([board](./SS.state.yaml); breakpoint `human`). `GRAPH_COPIES=3`: nodes 4 and 5, ack 2 of 3. |


#### Work

- Services `surreal-graph-1` (`127.0.0.1:28734`) and `surreal-graph-2` (`:28735`): own volumes, same image and cap, graph schema only. `repl_node` 4 and 5 in pool `graph`, zones 4 and 5.
- Graph set policy ([scale.md — replica sets and policy](../scale.md#replica-sets-and-policy)): `GRAPH_COPIES` (1 by default, 3 on this profile), `ack` a majority. The new copies join by snapshot from :28730 plus catch-up.
- Takeover reads `_repl:state` from 2 of 3, stores the new fence on those copies, and re-reads any copy whose `applied_lsn` moved, before it appends. Fewer reachable: graph writes wait; reads continue from any in-sync copy.
- A graph body that committed on one copy and was refused by another stays on that lsn. The refusing copy is `refused` and repaired ([scale.md — refused body](../scale.md#refused-body)); the committed copy is never restored to `prev`. The job is re-run from `lost` only after a divergent tail is outside the reference. Propagate an unacked graph entry only when it is the tip of the majority reference, and do it before any new lsn.
- Graph `lost(set, tags)` hook: re-run the jobs named in the tags (fixture jobs here; `graph_jobs` rows once step 7 is done). Skip the tag `hole`.
- Packs and hydrate pick any in-sync graph copy through the router, with `min_lsn` when they must see a job.
- Shipped: compose `surreal-graph-1` and `surreal-graph-2`; `venus_graph::set_graph_copies(ws, n)` seeds graph nodes 4 and 5 and raises the commit set to `copies = n`, `ack` a majority (`GRAPH_COPIES` applies it at migrate). Step 12's placement adds the new copies as `joining`, filled by snapshot from :28730 whenever the source is past 0, then catch-up of the tail (audit D13, taken 2026-12-13; an empty copy that is not `joining` and is at most `REPL_CATCHUP_BATCH` behind is replayed from 1); the writer takes the new `copies` and `ack` on its next placement pass (`refresh_policy`). `GraphOwner::lost` skips `hole` and `base`, records the job tags, hands them to a re-run channel (`GraphOwner::with_rerun`), and under `serve` puts the wiki's `graph_jobs` row back to `pending`. Packs and hydrate already read the commit set through `Router::read_set` with `min_lsn`.
- Bugs this step found in earlier code, all fixed:
  - **Claim without a majority.** `fence_read_set` counted the read set from copies on live nodes, so with two of three graph nodes `down` it chose a reference from one copy. It now needs `copies − ack + 1` of the set's configured copies, and reads `down` nodes too when too few are live.
  - **Catch-up joined two histories.** A copy that missed a claim (paused) could hold an entry a later writer replaced at the same lsn. Catch-up took the copy's own `applied_fence` as the first replayed entry's `prev_fence`, so the guard accepted the next entry. Catch-up now checks the target's tip against the source's log at that lsn first; a mismatch walks down to the common point, marks the copy `failed` (divergent), and starts the same repair as a live `divergent` reply (rebuild and `lost`, or a shard refill).
  - **`lost` never called for Venus.** `is_commit_set` returned false for any id not ending in `:commit`; Venus commit sets are `graph:{ws}`. It reads `layout_db` now (indexed on `commit_set`).
  - **Repair from the wrong copy.** `repair` compared with and rebuilt from the first other copy in map order; with three copies that could be a stopped one. It now uses an `in_sync` copy at or past the entry, not on a `down` node, and runs `ensure` on that copy and the refusing one only. Catch-up and rebuild sources skip `down` nodes and `joining` copies.
  - **Open follow-up.** In Divergent, the first rebuild of :28735 can stop part-way with `node 5 is down` (the monitor still had it `down` just after the pause). The copy then reached the reference in all three runs, but which path retries a `failed` copy inside the same writer was not traced. Confirm it, or add an explicit retry, before relying on it. Traced by the audit: nothing retries it in the same writer, and a copy switched to its rebuilt database is left `failed`; the fix is [scale-audit M8](./scale-audit.md#m8-repairs-have-no-retry-refused_again-is-never-repaired-or-replaced-and-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed).
  - **Graph snapshots failed to import.** A `TYPE RELATION` table's `in` and `out` are defined by SurrealDB itself; the export writes them again and the import reported "already exists". Those two are tolerated like H10's `f[*]`.
- **After the audit (2026-12-06; [scale-audit.md](./scale-audit.md)).** Decisions taken and written into scale.md, code still to change: the takeover read set counts only non-`joining` copies that hold a `_repl:state` row, an empty copy only when every copy answers empty, and a copy that shows up holding entries after a restart at 0 is `failed` as `survivor`, never rebuilt (D15 and D8, [C2](./scale-audit.md#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)); a set short of its majority gates its writes instead of blocking `Layout::open`, and `serve` starts the router and the monitor first (D11, [H9](./scale-audit.md#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)); `ack` is promoted to 2 once two copies are `in_sync` (D14, [H18](./scale-audit.md#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)) and `lost` receives the item ids of the discarded tail (D16, [M22](./scale-audit.md#m22-lost-cannot-re-run-the-lost-docs-in-production)). Fix the takeover rules before enabling `GRAPH_COPIES=3` anywhere. Taken 2026-12-21 (audit D17): a copy stays `joining` until a fill gave it rows; `ack` counts only copies `in_sync` above lsn 0 that hold a `_repl:state` row; a claim does not conclude a restart while a live member's state read only timed out. The code change is [H20](./scale-audit.md#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies).



#### Do not

- Ack a graph entry on one copy when `copies` is 3.
- Pick a graph takeover reference without a majority.
- Append a graph entry before the new fence is stored on the two copies the reference was chosen from.
- Submit a second graph body while the first has committed on fewer than two copies and is still on one of them.
- Put two graph copies in one zone.
- Rebuild the graph from markdown while a graph copy exists.



#### Test scenarios


| Name           | Pass                                                                                                                          |
| -------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| Majority ack   | Stop :28735. Graph entries ack on :28730 and :28734. Stop :28734 too: graph writes wait, reads still answer from :28730. Yellow, then red. |
| No lost ack    | Ack an entry on two copies, then wipe one of them. The entry is on the reference after takeover and on the rebuilt copy.     |
| Divergent      | Commit an entry on :28735 only under the old fence (not acked). Pause :28735, take over on :28730 and :28734, write one entry, resume :28735. It replies `divergent`, its job reaches `lost` and is re-run, and :28735 is rebuilt by snapshot to the reference’s `(applied_lsn, applied_fence)`. The reference log does not also contain that old body. |
| Short of ack   | `ack` 2. One graph copy commits, another refuses the body once, the third is down. The committed copy keeps the entry. The refusing copy is rebuilt by snapshot from it, and the call returns `Ok` at the same lsn with the entry on two copies. `lost` is not called. |
| Quorum wait    | With only :28730 reachable, a new writer’s takeover waits. When :28734 returns, it picks the higher of the two.                |
| Fresh read     | A read with `min_lsn` of the last acked entry never returns from a graph copy behind it.                                     |


- **How:** `cargo test -p venus-graph --test graph_copies --features fault` with profile `graph` up.




<a id="14-step-backup"></a>

### 14. step-backup

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · **14** · [15](#15-step-split) · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 14                                                      |
| **id**        | `step-backup`                                           |
| **title**     | Log archive, nightly export, point-in-time restore      |
| **dependsOn** | `step-graph-copies`                                     |
| **kind**      | implement                                               |
| **status**    | **pending** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- Object store through the `object_store` crate at `REPL_ARCHIVE_URL`: `file://` in dev and tests, `s3://` in production. Per-set policy `archive`: on for graph sets, off for search sets.
- Archive ([scale.md — log retention](../scale.md#log-retention)): before trimming `_repl_log:A..=B` on a graph set, write that range to `{set_id}/log/{A}-{B}`. Trim only after the write succeeded. Archive unreachable: no trim, the log grows, health yellow.
- Nightly export ([scale.md — backups](../scale.md#backups)) at `REPL_BACKUP_AT` (03:00 UTC): from one in-sync graph copy, read `L0` and its fence, `GET /export`, write `{set_id}/base/{L0}`.
- Restore `restore(set, upto_lsn)`: import the newest base at or below `upto_lsn` into an empty copy, replay archived and live entries up to `upto_lsn`, set `_repl:state`.
- Graph `rebuild(set)` hook: restore to the newest `lsn` in the archive, then catch up from any live copy; with no backup, re-run fixture jobs (the extractor comes next board).



#### Do not

- Trim a graph entry that is not archived.
- Archive search sets.
- Rebuild a graph from markdown while a backup exists.



#### Test scenarios


| Name            | Pass                                                                                                                  |
| --------------- | --------------------------------------------------------------------------------------------------------------------- |
| Archive         | After retention runs, every trimmed graph range is in the archive, contiguous from 1, and no search range is.         |
| Archive down    | With the archive path unwritable, nothing is trimmed and health is yellow. When it returns, the backlog is archived and trimmed. |
| Nightly         | A forced run writes `{set_id}/base/{L0}` from an in-sync copy while writes continue.                                 |
| Point in time   | Restore to `lsn` N into a scratch database: rows equal a copy taken at N; entry N + 1’s change is absent.            |
| All graph lost  | Wipe all three graph copies. The `rebuild` hook restores from base and archive. Every acked entry and every edge is back. |


- **How:** `cargo test -p venus-graph --test backup` with profile `graph` up and `REPL_ARCHIVE_URL` pointing at a temp dir.




<a id="15-step-split"></a>

### 15. step-split

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · **15** · [16](#16-step-security-audit)


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 15                                                      |
| **id**        | `step-split`                                            |
| **title**     | Split by doubling, epoch rebuild                        |
| **dependsOn** | `step-third-node`                                       |
| **kind**      | implement                                               |
| **status**    | **pending** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

- Split `c → 2c` ([scale.md — shards](../scale.md#shards)):
  1. Set `shard_count_next = 2c`. Create sets `search:{ws}:{epoch}:{s + c}` on their rendezvous homes. Fill them in one refill pass over `_layout_item`: set `s + c` takes the items whose `key % 2c = s + c`.
  2. Live writes apply to both shard counts. Reads stay on `c`. A named doc is read from `key % shard_count` of that count.
  3. When every new set has an in-sync copy whose cursor is at the commit head, flip in one Postgres transaction: `shard_count = 2c`, `shard_count_next = null`.
  4. One entry per old set deletes the items where `key % 2c ≠ s`, by the `rids` stored in `_layout_item`. The router removes duplicate ids until then.
- Rebuild (any other change, including a shrink): `epoch + 1`, new sets filled by a refill pass over `_layout_item`, dual writes, flip, then drop the old epoch’s sets and databases. The owner is not called.
- Trigger: the writer’s 30 s sweep starts a split when a shard copy is over 2 GB, over 500k headings, or its `@@` p95 is over `SEARCH_P95_TARGET_MS`. Thresholds are environment variables. Never past 64 shards.



#### Do not

- Flip `shard_count` before every new set has an in-sync copy at its head.
- Fill a new shard from a sibling shard.
- Ask the owner to refill a shard.
- Rehash `doc_id` or key shards by node count.
- Stop writes or reads for a split.



#### Test scenarios


| Name          | Pass                                                                                                                 |
| ------------- | -------------------------------------------------------------------------------------------------------------------- |
| Split         | Fixture wiki 2 → 4 under continuous writes, with the commit log trimmed before the split. Old shards 0 and 1 keep their sets; only sets 2 and 3 are built, from `_layout_item`. Afterwards each doc is on exactly `hkey % 4`, and old shards hold none of the moved `rids`. |
| No early flip | With one new set’s copy held behind its head, the flip does not happen and reads stay on 2 shards.                   |
| Reads during  | `@@` during the split returns each fixture once.                                                                     |
| Shrink        | 4 → 2 builds epoch 1, flips, and drops epoch 0’s databases. Reads never miss a doc.                                  |
| Trigger       | With the heading threshold at 100, 150 bulk headings in one shard start a split.                                     |
| Cap           | A split past 64 shards is refused.                                                                                   |


- **How:** `cargo test -p venus-graph --test split` with profile `graph` up.




<a id="16-step-security-audit"></a>

### 16. step-security-audit

[Back to overall summary](#steps-summary). Steps: [1](#1-step-recon) · [2](#2-step-compose) · [3](#3-step-schema) · [4](#4-step-repl-core) · [5](#5-step-layout) · [6](#6-step-project) · [7](#7-step-enqueue) · [8](#8-step-query) · [9](#9-step-heading-keys) · [10](#10-step-recover) · [11](#11-step-monitor) · [12](#12-step-third-node) · [13](#13-step-graph-copies) · [14](#14-step-backup) · [15](#15-step-split) · **16**


|               |                                                         |
| ------------- | ------------------------------------------------------- |
| **n**         | 16                                                      |
| **id**        | `step-security-audit`                                   |
| **title**     | Rerun security-audit-review                             |
| **dependsOn** | `step-graph-copies`                                     |
| **kind**      | review                                                  |
| **status**    | **pending** ([board](./SS.state.yaml); breakpoint `human`) |


#### Work

Rerun [security-audit-review](../../../../.claude/skills/security-audit-review/SKILL.md) on the code this board ships. The skill audits one target. A whole-codebase target, and any target that moved a trust boundary, runs `deep`: the parent maps the surface once, one hunter covers each ledger group, a fresh verifier takes each candidate, and a second verifier takes the confirmed set. The parent is the only writer of the shared files. Steps 14 and 15 have no code yet, and a design review of a step finishes before this skill runs on that step.

Four runs. The first is one invocation over everything that is already one state machine. The other three are separate invocations, because each is a boundary the first run does not contain.

1. **Shipped writer, one `deep` invocation, starts now.** Target: `crates/surrealastic` and `crates/venus-graph` (steps 4–13, and the Venus crossings in steps 6–9). These steps share `Writer`, `LaneCopy`, `Layout`, and `repl_copy.state`. One audit per step would hunt `classify`, `apply`, snapshot, and the fence again in each run. [scale-audit.md](./scale-audit.md) is the design review this run follows: same work directory `.review-work/scale-audit/`, extend `01-rules.md`, leave its ids as they are. `--known` is that file’s security findings. H1 and M5 are done, so the classifier under review is the variant one, which is the escalation that audit already asked for. Inside this one invocation the hunters stay separate, one per ledger group: peer replies into copy state (classification, unmarshalling, poisoning, state-wedge); operator strings and the Postgres map (injection, validation, authz); the body, `rids`, and the read path (injection, poisoning, secrets-logging); lease and membership writes (authz). That split is the skill’s Phase 2. It is not four more invocations.
2. **Archive, its own `deep` invocation, after step 14.** The new boundary is `REPL_ARCHIVE_URL`, the export file, and restore import: filesystem, a poisoned body replayed from the archive, and who may read that URL. A design review of step 14 comes first. Own work directory, so the shipped register is read and not rewritten in the same files mid-run.
3. **Split, its own `deep` invocation, after step 15.** The new boundary is a second database switched in while readers are live, and an epoch whose copies must not open `in_sync` on empty data. State-wedge and authz. A design review of step 15 comes first. Own work directory.
4. **Build and deploy, a `quick` invocation, any time.** `--focus supply-chain,transport`. Compose, the image pin, default credentials, plaintext off loopback. The writer’s register is not required past the defaults in [scale.md](../scale.md#defaults).

Steps 1–3 sit in runs 1 and 4: compose and the image are the deploy run, and the schema statements are the writer run. Step 9 is the record-id shape on the read path of run 1.


#### Do not

- Audit steps 1–15 as one target in one turn. Steps 14 and 15 are not in the tree, and one ledger over every boundary cannot be closed in that turn.
- Run this skill on step 14 or step 15 before that step’s code exists and its design review is finished.
- Run a design review of the same target in the same turn.
- Renumber the scale-audit rule register.
- Probe a live system. The skill is static.


#### Test scenarios


| Name | Pass |
| --- | --- |
| Shipped writer | One `deep` report, `writer-security-audit.md`, from work directory `.review-work/scale-audit/`. Every coverage row is `covered` or `not_applicable`. Every candidate is `confirmed`, `needs_validation`, or `rejected`. The report and `findings.json` agree. |
| Archive | After step 14, the same close rule in that step’s own work directory and report. |
| Split | After step 15, the same close rule in that step’s own work directory and report. |
| Deploy | A `quick` report whose ledger rows are supply-chain and transport. |


- **How:** the `security-audit-review` skill, mode `audit`, profile `deep` for the writer, the archive, and the split, and profile `quick` with `--focus supply-chain,transport` for deploy. There is no cargo test. The accept rule is a closed ledger.




## After this board

Next board: [extraction](../extraction/plan.md) reads committed markdown and the sidecar into the graph, then projects each doc with this writer. The graph `rebuild` hook gains re-extraction from git. Heading vectors are [board 5](../vectors/plan.md). The semantic model is [board 6](../semantic/plan.md). NER stays off on the extraction board.

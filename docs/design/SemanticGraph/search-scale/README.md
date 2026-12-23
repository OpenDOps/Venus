# Search scale

**Status:** steps 1–13 of the first board done (step 13, three graph copies, on 2026-12-04); steps 14–15 (backup and archive, split) are next. The shipped system was audited as a whole on 2026-12-04–06: [scale-audit.md](./scale-audit.md) (the issues of the 2026-12-04–06 passes, plus the findings of the fix run; decisions D1–D21 taken, D7 and D13 on 2026-12-13, D17–D19 on 2026-12-21, and D20–D21 on 2026-12-23; its fix order is the work before step 14). The run's ledger stays in [scale-audit-refindings1.md](./scale-audit-refindings1.md); the tasks it found are issues of the audit. The follow-up rereview of the issues that waited for a choice is [scale-audit-rereview1.md](./scale-audit-rereview1.md). Every search shard and every wiki graph is a set of equal copies, written through **surrealastic** (`crates/surrealastic`) with a fence, a contiguous `lsn`, and a per-copy log ([scale.md](../scale.md)). Step 5 adds the layout in that same crate and moves the step-3 allocation rows onto it. Profile `graph` starts the three processes. Image `surrealdb/surrealdb:v2.7.0`. First board: [plan.md](./plan.md).

Word search is a projection of heading and mention text. It is not the graph. Edges, `mention.norm`, and model binds stay on `surreal-graph`. How this cluster compares with Elasticsearch, and how a Tantivy index replaces `SEARCH` later: [semantic graph README — Compared with Elasticsearch](../README.md#compared-with-elasticsearch). How a question is answered once the graph exists, with keyword lookup kept and vector search set aside: [locate](../locate.md).

## What runs on a search node

The same **SurrealDB server binary** as the graph (`surrealdb/surrealdb:v2.7.0`, `surreal start --strict rocksdb:…`). SurrealDB does not ship a search-only build. A search node does **not** load the graph. `--strict` makes a `USE` of a missing database an error, so a read of a dropped database fails over instead of answering `[]` (audit D18, taken 2026-12-21).

| On a search node | Not on a search node |
|---|---|
| Namespace `search`, one database per shard copy: `⟨{workspace_id}_{epoch}_{shard}⟩` | Namespace `graph` |
| `page`, `heading`, `mention` text fields, `_repl:state`, `_repl_log` | `RELATE`, `links_to`, terms, symbols |
| `SEARCH` indexes (`heading_text`, `mention_text`) | Model edges, evidence quotes |
| Its own RocksDB volume and memory cap | The wiki git tree, Yjs, Postgres `crdt_*` |

`RELATE` is unused here. The full server is the process. The schema is search-only. Do not point `GRAPH_URL` at a search node.

## Cluster

SurrealDB does not shard or replicate a RocksDB file. **Surrealastic** (`crates/surrealastic`), inside `venus-graph`, replicates each database and places integer keys across shard databases. Postgres holds the map. Search nodes never talk to each other.

A **shard** is a slice of integer keys. Venus passes `hkey`. Each shard is one **replica set**: equal copies, one database each, on different nodes. Sibling shards are not backups of each other.

```text
venus-graph (writer lease for this wiki)
    │  one log entry per shard, to every in_sync copy at once
    ▼
surreal-search-0              surreal-search-1
  copy of shard 0               copy of shard 0
  copy of shard 1               copy of shard 1
```

Dev shape, and [the first board](./plan.md): `shard_count = 2`, `replica_count = 1`, two search nodes. Two copies per shard on two nodes puts both shards on both nodes.

| Piece | Rule |
|---|---|
| **Shard key** | The layout computes `key % shard_count`. Venus sets `key = hkey`, `hkey` = first 8 bytes of `sha256(doc_id)`, big-endian, shifted right by 1. Not the node count. [scale.md — shards](../scale.md#shards) |
| **Copies** | `1 + replica_count` per shard, in distinct zones. Each takes writes and reads. |
| **Placement** | Rendezvous hashing over `(set_id, node_id)` in pool `search`. Exact for any N. [scale.md — placement](../scale.md#placement) |
| **Write** | One `layout.write`. The commit set acks, then one log entry per touched shard goes to every `in_sync` copy in parallel, as each pack of the job commits. Acked on **one** copy. The caller does not see a shard failure. A shard entry every copy refuses is parked on that shard, not retried. [scale.md — write path](../scale.md#write-path) |
| **Guard** | Each copy checks the lease `fence` and that the entry’s `prev` equals its own `applied_lsn`. Otherwise `fenced`, `gap`, or `divergent`. [scale.md — guarded write](../scale.md#guarded-write) |
| **Read** | Any `venus-graph` process. One `in_sync` copy per shard, fewer requests in flight, hedge after p95, fail over in the same request. [scale.md — read path](../scale.md#read-path) |
| **Catch-up** | The writer reads `_repl_log` entries after the lagging copy’s `applied_lsn` from an in-sync copy, and replays them in order. Snapshot when the log no longer reaches back. The layout refills from the commit set’s `_layout_item` only when no copy is left, or when the shard’s cursor is behind the retained commit log. |
| **Adding a node** | Next `node_id`. Only shards whose rendezvous homes now include it move one copy, by snapshot and catch-up. No `doc_id` changes shard. |
| **Changing `shard_count`** | Split by doubling, keeping half the rows in place. Any other change refills new sets from `_layout_item` under a new `epoch`. |

Tables, exact columns, and defaults: [scale.md — Postgres tables](../scale.md#postgres-tables). In short: `repl_lease` (writer and monitor leases, `fence`), `repl_node` (`pool`, `zone`, `weight`, `state`), `repl_set` (one per shard and one per wiki graph, `copies`, `ack`), `repl_copy` (one row per copy: `state joining | in_sync | lagging`, `applied_lsn`), and `layout_db` (`commit_set`, `epoch`, `shard_count`, `shard_count_next`, `replica_count`, `shard_ack`). No role column.

| Health | Meaning |
|---|---|
| **Green** | Every shard has `1 + replica_count` `in_sync` copies on `up` nodes. |
| **Yellow** | Every shard has at least one `in_sync` copy. Some have fewer, or a shard holds a parked commit (every copy refused it). Writes and reads continue. |
| **Red** | A shard has no `in_sync` copy. Those docs are absent from word search. The graph still answers links and `norm`. |

## High availability

`replica_count` counts extra copies. `1` means two copies total. Elasticsearch’s default replica count is 1.

| Nodes | `replica_count` | One node dies | A new copy while it is still dead |
|---|---|---|---|
| 2 | 1 | Search stays up. The other copy of every shard is on the survivor. No write gap. | No. A second death rebuilds from the graph. **This board.** |
| **3** | **1** | Search stays up. The other copy is on a survivor. | **Yes.** After the delay, the next node in that shard’s ranking takes a new copy. **HA default.** |
| 3 | 2 | Two copies stay up. | Yes, and the index was stored three times. Not the default. |

Three nodes with `replica_count = 1` is the durable layout: lose one node, then a replacement copy lands on the third node without raising the replica count. `replica_count = 2` is for surviving two search nodes down at once before that replacement exists.

There is no leader and no separate trio of “master” nodes. Cluster state is Postgres. A wiki’s writer changes its copy rows. The monitor changes node state.

## Running `venus-graph serve`

Every `serve` process routes reads, holds `writer:{ws}` for the workspaces it can claim, and runs the monitor while it holds lease `monitor`. Run two or more of them for HA: the others take a writer lease or `monitor` over within one lease (10 s) after a process stops.

| Variable | Meaning |
|---|---|
| `DATABASE_URL` | Postgres with the `repl_*` tables and `layout_db`. Required. |
| `VENUS_GRAPH_WORKSPACES` | Comma-separated workspaces this process may write. Required. |
| `VENUS_GRAPH_HOLDER` | Lease holder name. Default: `venus-graph-{host}-{pid}-{start}`. Two processes must never share one: a claim by the same holder counts as a renewal. Set it only to a value unique per process. |
| `REPL_*`, `SEARCH_*` | Timers and limits from [scale.md — defaults](../scale.md#defaults). |
| `GRAPH_COPIES` | 1 in dev. 3 for HA: graph nodes 4 (:28734) and 5 (:28735) join, and each wiki graph acks on 2 of 3. Raising it later is in place: `copies` go to 3 first and `ack` follows to 2 once two copies are `in_sync` above lsn 0, so no write waits for the join. The new copies join by snapshot plus catch-up of the tail once the source is past 0; a source within one batch, on a copy that is not `joining`, is replayed (audit D13). A copy stays `joining` until a fill gave it rows (audit D17). |
| `VENUS_GRAPH_DEV_SHAPE` | Seeds the dev nodes when set to `1` or `true`. Otherwise the shape seeds only an empty `repl_node`, or a map whose pool `graph` holds no node but the dev shape's. Join the first graph node before the first `serve` start (audit D19, taken 2026-12-21). |

- **It keeps running without a writer lease.** A process whose workspaces are all held elsewhere still routes reads and stands by for `monitor` and for any writer lease that expires. It does not exit. A supervisor that waited for that exit must not. A workspace whose lease this process lost or never got is claimed again on a backoff; a layout whose writer was fenced is dropped, and its tasks exit at once, so a stopped writer changes no copy row and drops no database. A workspace whose graph set is short of its majority at start does not hold back the router, the monitor, or the other workspaces: only that wiki’s writes wait.
- **Stopping.** `Ctrl-C` (SIGINT) ends it. Any other kill is the same as a crash: its leases expire after one lease, then another process claims them. Nothing is lost: a new writer reads every copy's position before it writes (recover.md step 5).
- **Node states** (`up`, `suspect`, `down`) are written only by the monitor ([scale.md — failure detection](../scale.md#failure-detection)). `draining` is set by an operator and left alone. Do not write `up` or `down` by hand while a monitor runs; it corrects the row on its next probe. A writer that keeps reaching a node whose row says `down` treats it as up after `REPL_DOWN_MS`.
- **Adding a search node.** Start it with its own volume, then `Cluster::join_node("search", url, zone, weight)`: the id comes from `repl_node_seq`. Every writer moves the copies for which it is now a home, and removes the old ones once the new ones are `in_sync`.
- **The first graph node.** Join it before the first `serve` start. The dev shape seeds node 0 when pool `graph` holds no real node, including a deployment that joined only search nodes first (audit D19).
- **Taking a node out.** `Cluster::drain_node(id)`: its copies move to their next homes, then the monitor marks it `removed`. A drain never takes a set below `copies` `in_sync` copies: with no spare zone, the copy stays on the draining node, the node stays `draining`, and the writer warns once per set. A node that died for good: `Cluster::remove_node(id)`; its replacements (placed after `REPL_REALLOCATE_DELAY_MS`) stay, and it is also the way to force a stuck drain. A removed id is never reused: `add_node` with it is refused, and the same machine joins again under a new id with an empty volume.
- **Health** per pool: `Cluster::pool_health("search" | "graph")`, worst set first (red, then yellow, then green).

## Rebuild

A lagging copy is refilled from another copy of **that shard**, through the writer: log entries after its own `applied_lsn`, or a snapshot. Only a shard with no copy left is refilled by the layout from the commit set. Shard 1 cannot recreate shard 0, and search nodes never connect to each other.

| Lost | Restore | Then |
|---|---|---|
| Some entries on one copy | Catch-up from an in-sync copy’s `_repl_log` | `in_sync`. Green. |
| A write whose copies did not answer (a timeout after the send, a reset) | The lsn stays occupied and the writer resends the same body until `ack` copies hold it; never a second body at that lsn | `Ok` once `ack` copies hold it. |
| One node, back inside the delay | Catch-up for each copy on it, from its own `applied_lsn` | Green. No copy moved. |
| One node, past the delay | New copy on the next ranked node: snapshot, then catch-up | Green on the remaining nodes. |
| One volume wiped | Replay from 1 if the log reaches back, else snapshot | Green. |
| Divergent copy | Snapshot from an in-sync copy of that shard. The owner is not called. | Green. |
| Every copy of a shard | The layout refills it from `_layout_item` on the commit set | Red until the first copy is `in_sync`. |
| A shard entry every copy refuses | Parked on that shard with the reason; later commits keep applying | Yellow until an operator releases or drops the item. |
| Two graph copies wiped, the third silent at the claim | The claim waits for the third copy. A copy that answers holding entries after a restart at 0 is `failed` as `survivor` and never rebuilt | The operator exports it first. |
| All search nodes | The commit set, every shard | Shard cursors catch up. |

Lose every copy of a shard and the graph still has the rows. Elasticsearch cannot do that step unless a snapshot exists. Do not rebuild a shard from markdown while the graph for that SHA exists.

## Schema

Ids match the graph (`page:⟨docId⟩`, `heading:[docId, blockId]`, `mention:[docId, blockId, kind, start]`). A document’s rows are deleted by an id range on `docId`, not by a field scan.

Each shard copy is one database with this schema. The name is `⟨{workspace_id}_{epoch}_{shard}⟩`.

```surql
DEFINE NAMESPACE search;
DEFINE DATABASE ⟨77e4a2b1-8b40-5979-a73c-fd4477216d00_0_0⟩;

-- layer tables, same on every replicated database: scale.md#the-log
DEFINE TABLE _repl SCHEMAFULL;
DEFINE TABLE _repl_log SCHEMAFULL;

DEFINE TABLE page SCHEMAFULL;
DEFINE FIELD git_path    ON page TYPE string;
DEFINE FIELD title       ON page TYPE string;
DEFINE FIELD indexed_sha ON page TYPE string;

DEFINE TABLE heading SCHEMAFULL;
DEFINE FIELD doc_id      ON heading TYPE string;
DEFINE FIELD block_id    ON heading TYPE string;
DEFINE FIELD level       ON heading TYPE int;
DEFINE FIELD text        ON heading TYPE string;
DEFINE FIELD body        ON heading TYPE string;
DEFINE FIELD gist        ON heading TYPE option<string>;
DEFINE FIELD indexed_sha ON heading TYPE string;

DEFINE TABLE mention SCHEMAFULL;
DEFINE FIELD doc_id      ON mention TYPE string;
DEFINE FIELD block_id    ON mention TYPE string;
DEFINE FIELD kind        ON mention TYPE string;
DEFINE FIELD text        ON mention TYPE string;
DEFINE FIELD norm        ON mention TYPE string;
DEFINE FIELD indexed_sha ON mention TYPE string;

DEFINE ANALYZER wiki TOKENIZERS class FILTERS lowercase, ascii;
DEFINE INDEX heading_text ON heading FIELDS text, body SEARCH ANALYZER wiki BM25;
DEFINE INDEX mention_text ON mention FIELDS text, norm SEARCH ANALYZER wiki BM25;
```

SurrealDB 3 spells `SEARCH` as `FULLTEXT`. `HIGHLIGHTS` stays off until a person sees snippets. No HNSW on this board ([vectors](../vectors/plan.md) adds it). No `RELATE`.

A log entry replaces each document’s rows in one guarded transaction on every `in_sync` copy. The layout applies that entry after the commit set acks. A copy that failed is `lagging`, and the cluster is yellow until catch-up. The owner does not stamp `page.search_sha` from a shard ack.

BM25 score is per shard copy. A term in half or more of the headings **in that shard** scores 0. A new wiki has one shard, so that clamp and the score scale are wiki-wide. Exact `norm` stays on the graph.

## Memory

Each search node: cap 1 GB, `SURREAL_ROCKSDB_BLOCK_CACHE_SIZE` 64 MB, derived from **that** cap. An uncapped host makes RocksDB request about half of machine RAM minus 1 GB. A hot node’s cap can rise without touching the graph process. A larger node gets a higher `weight` and takes more copies.

## Do not

- Define namespace `graph` or a `SEARCH` index on `surreal-graph`.
- Ask SurrealDB to replicate RocksDB or to choose `shard_count`.
- Set `shard` with `hash %` the node count, or place copies with `% N`.
- Write a search row outside surrealastic.
- Put two copies of one shard in one zone.
- Let search nodes connect to each other, or refill a shard from a sibling shard.
- Treat `replica_count = 2` as the default.
- Mix two workspaces in one search database.
- Block `last_flushed` on a search write.

# Scale — graph store and search store

**Status:** design. Same engine as [store.md](./store.md): **SurrealDB**. Two roles: the **graph** (truth for links, mentions, and model binds) and **search** (a projection of heading and mention text). **Surrealastic** (`crates/surrealastic`) is the extension between them and Venus: replication, sharding, and clustering, in the style of a search cluster, on stock SurrealDB servers. Venus calls it once per job. Cluster summary, search schema, and memory: [search-scale](./search-scale/README.md). Boards: [README — boards](./README.md#boards). First board: [search-scale/plan.md](./search-scale/plan.md).

Traversal, mentions, and model edges stay in the graph namespace ([store](./store.md)). A `@@` query hits the search namespace only, then hydrates ids from the graph when the graph answers.

## Layers

**Surrealastic** is that extension: one crate, two parts. The layout places a write. Replication makes each database durable. SurrealDB stores the bytes. Postgres only remembers who may write and where the copies live.

```mermaid
flowchart TB
  V["Venus · venus-graph<br/>pages, edges, hkey<br/>one write per job"]
  subgraph ext ["surrealastic"]
    L["Layout<br/>key % shard_count<br/>queue, refill, split"]
    R["Replication<br/>fence, lsn, log<br/>fan-out and catch-up"]
  end
  G["Graph commit set<br/>links and mentions<br/>majority ack"]
  S["Search shards<br/>word-search projection<br/>ack on one copy"]
  P["Postgres<br/>leases, fences, copy map<br/>not on the data path"]

  V --> L --> R
  R --> G
  R --> S
  L -.-> P
  R -.-> P
```

Solid arrows are the write. Dotted arrows are the map: a lease claim, a copy changing state, `NOTIFY repl_map`. A single log entry does not touch Postgres.

| Layer | Why it is separate | What it does |
|---|---|---|
| **Venus** | The product knows a page, an edge, and `hkey`. Surrealastic stays free of those types, so another index can use the same path. | Builds the graph body and one search item per doc (`key = hkey`, `item = doc_id`, the doc’s record ids). Calls `surrealastic` once. Returns each set’s schema from `schema(set)`. Registers `rebuild` / `lost` only for the graph commit set. |
| **Layout** (surrealastic) | Shard count, a down shard, and a split are placement problems. The product should not learn which shard lagged. | Writes the commit set, then applies each item to `key % shard_count`. Keeps a shard queued until a copy acks, and rebuilds that queue from shard cursors after a takeover. Refills an empty shard, and fills a split, from the current items. |
| **Replication** (surrealastic) | SurrealDB does not replicate a RocksDB file, and the server has no hook on its write path. A fork would be rebased on every release. | One replica set: guarded log entry, fence, contiguous `lsn`, fan-out, catch-up, snapshot, takeover. Copies are equal. Postgres names the writer. |
| **Graph commit set** | Model edges are expensive and are not in git, so this database is the durable truth. Traversal needs the whole wiki in one database. | SurrealDB, namespace `graph`. Majority ack. Holds pages, edges, and `_layout_item`: the current item for each key, which the layout reads to fill a shard. |
| **Search shards** | Word search is heavier than edges and can be rebuilt. It gets its own memory cap and can lose a copy without stopping the graph. | SurrealDB, namespace `search`, one database per shard. Ack on one copy. Full-text indexes only. No edges. |
| **Postgres** | Something outside the data path must hand out the writer lease and record where copies live. The log stays next to the data so a map query is not on every write. | `repl_lease`, `repl_node`, `repl_set`, `repl_copy`, `layout_db`. Written when a lease is claimed or a copy changes state. |

## Why two stores of the same engine

A graph write and a search posting cannot share one transaction once they are different processes. Venus accepts that gap because the graph is replicated and search can be rebuilt from it. The gap is one way: search is behind the graph, or equal to it, or short of one item that every shard copy refused and an operator has not released ([write path](#write-path)). Search never knows an edge the graph has dropped.

Exact lookups stay on the graph and do not wait for the projection: `norm` (UUID, email, endpoint), `RELATE`, unresolved `links_to`. Those are the pack. Word search is the leftover (a heading body, a rare word, later a person typing in a box). That leftover is what moves to the second store when readers or a large wiki make postings heavier than edges.

| Role | Holds | Does not hold |
|---|---|---|
| **Graph** | Pages, headings (including `body` for evidence), mentions, terms, symbols, all `RELATE` edges, model binds, `hkey` | A `SEARCH` / full-text index |
| **Search** | A copy of page title, heading `text` + `body` + gist, mention `text` + `norm`, and the full-text indexes | Edges, quotes, confidence, the semantic model |

| | Graph | Search shard |
|---|---|---|
| Namespace | `graph` | `search` |
| Database | `⟨workspace_id⟩` | `⟨{workspace_id}_{epoch}_{shard}⟩` |
| Replica set | one per wiki, pool `graph` | one per shard, pool `search` |
| Copies | 3 in HA, 1 in dev | `1 + replica_count` |

Every copy also holds the layer’s two tables, `_repl:state` and `_repl_log` ([The log](#the-log)). A graph copy also holds `_layout_item`, and a shard copy holds `_layout:cursor` ([The layout](#the-layout)). Indexes do not cross databases. BM25 is per shard copy.

## Durability

Most of the graph can be rebuilt from git: tree-sitter, Aho–Corasick, and regex are deterministic. **Model edges cannot.** They cost model calls, come out differently each time, and are not in git. So the graph is replicated with a **majority** acknowledgement and backed up. A graph write that was acknowledged survives the loss of any one copy.

Search is a projection. Every search row can be rebuilt from the graph commit set. A search copy exists for **availability** and **read throughput**. A search write needs **one** copy. A search shard that loses every copy is refilled by the layout from that commit set, never from a sibling shard.

Replication does not undo a bad write or a delete. Backups do ([Backups](#backups)).

## The replication layer

Replication inside `crates/surrealastic` replicates **any** SurrealDB database. It has no Venus types: no page, no doc, no shard rule. `venus-graph` links the crate in, so one process manages, writes, routes, and monitors.

```text
claim(set)                   → Writer        lease + fence from Postgres
writer.write(set, tx, tag)   → lsn           acked per the set's policy
read(set, query, min_lsn?)   → rows          any in-sync copy at or past min_lsn
hooks: schema(set)  → DDL                    statements every new copy gets before its first entry
       rebuild(set)                          owner refills a set with no copy left
       lost(set, tags, items)                owner redoes work a resync discarded (items: the item ids of the discarded tail)
```

| Owned by surrealastic replication | Owned by surrealastic layout | Owned by Venus |
|---|---|---|
| Leases and fence, `lsn`, the log, the guarded transaction, fan-out inside one set, ack, catch-up between copies, snapshot, takeover, divergence of one copy, retention, applying a set’s schema on a new copy, rendezvous placement, the monitor, the map cache, copy choice, hedging, failover | Which shard set a `key` lands on, the commit set, `_layout_item`, the shard cursor, apply after the commit, queued apply and its rebuild after takeover, refill of a shard from `_layout_item`, split and dual-apply | The statements in each body, the integer `key` (`hkey`), the item id (`doc_id`) and record ids, graph schema and search schema (through `schema`), BM25 merge, hydrate. `rebuild` / `lost` only for the commit set |

### Why a layer, not a SurrealDB patch

- The SurrealDB server is BSL-licensed. A fork is rebased on every release. The server has no hook in its write path.
- SurrealDB changefeeds are asynchronous and per table. Replicating from them needs a leader copy, which brings back failover and serial round trips.
- A layer above the server replicates **transactions**. Each process stays `surreal start --strict rocksdb:…`. The layer can later run as its own proxy binary without changing this design.

### Replica sets and policy

A **replica set** is one database with equal copies on different nodes in different zones. Every copy takes writes. Every in-sync copy serves reads. There is no leader copy.

| Policy | Graph set | Search set |
|---|---|---|
| Copies | 3 (HA). Dev: 1. | `1 + replica_count` (2) |
| `ack` | **2** (majority) | **1** |
| Writes continue with | 2 of 3 copies up | 1 copy up |
| Acked write survives | loss of 1 copy | loss of every copy (refilled from the graph) |
| Takeover reads | a majority of copies | every reachable copy |
| `rebuild` hook | Re-extract from git, then import model edges from the latest backup | The layout refills that shard from `_layout_item` on the commit set. The owner is not called |
| `lost` hook | Re-run those graph jobs | The layout refills the shard from the commit set. The owner is not called |

Raising a wiki from 1 to 3 graph copies (`GRAPH_COPIES=3`, `set_graph_copies`) raises `copies` first and keeps `ack` at 1; the writer promotes `ack` to 2 once two copies are `in_sync` above lsn 0 and hold a `_repl:state` row. A copy that is still empty stays `joining` until a fill gave it rows, and it is not one of the two. No write waits for a join, and during the window durability is what it was before (audit D14; amended 2026-12-21, audit D17).

## Roles

| Process | Does | Never |
|---|---|---|
| **Writer**: the `venus-graph` process holding lease `writer:{workspace_id}` | Calls the layout once per job, then catch-up, joins, snapshots, splits, and log retention | Writes without the lease. Learns which shard lagged. |
| **Router**: any `venus-graph` process | Reads graph and search sets, merges, hydrates. Keeps the map in memory. | Writes. Needs a lease. |
| **Monitor**: the `venus-graph` process holding lease `monitor` | Probes nodes, writes node state | Writes data or copy state. |
| SurrealDB copy | Stores data and its own log. Enforces fence, no gaps, no divergence. | Opens a connection to another copy. |
| Postgres | Map, leases, fences | Holds the log. Is read per write or per query. |

One wiki has one writer at a time. Many wikis have many writers in parallel. Write throughput grows with wikis. Inside one wiki, each replica set has its own queue, and sets run in parallel.

## The log

Every copy keeps its own log, in **its own database**, next to the data, in the same RocksDB file. The log entry, the data change, and the position are written in **one transaction**. A copy never has data without its log entry, or a log entry without its data. After a crash its log, its position, and its data agree.

```surql
DEFINE TABLE _repl SCHEMAFULL;              -- one row: _repl:state
DEFINE FIELD fence         ON _repl TYPE int;
DEFINE FIELD applied_lsn   ON _repl TYPE int;
DEFINE FIELD applied_fence ON _repl TYPE int;

DEFINE TABLE _repl_log SCHEMAFULL;          -- one row per applied write, id = lsn
DEFINE FIELD fence         ON _repl_log TYPE int;
DEFINE FIELD tag           ON _repl_log TYPE string;
DEFINE FIELD body          ON _repl_log TYPE object;   -- statements + parameters
DEFINE FIELD digest        ON _repl_log TYPE string;   -- xxh3 of statements + parameters, bound by the writer (audit D2)
DEFINE FIELD at            ON _repl_log TYPE datetime;
```

| Term | Rule |
|---|---|
| `lsn` | Per replica set. Contiguous: 1, 2, 3, … The writer issues `head + 1`. |
| `fence` | Per wiki writer lease. +1 each time a different process claims it. Stored on every entry. |
| `(lsn, fence)` | Identifies an entry. Two copies with the same pair at the same `lsn` have the same history up to it, as Raft’s index and term. The `digest` makes that checkable: the same pair with another digest is another body. |
| `tag` | Opaque to the layer. Venus puts the job id there (fixture tests: the doc ids). Which docs a discarded tail names is read from `_layout_commit` on that copy, not from the tag ([divergence](#divergence)). |

The `lsn` is the record id, and it is an **integer**: `_repl_log:42`. RocksDB keys are ordered by table and id, so a range of ids is a key-range read in `lsn` order, with no secondary index:

```surql
SELECT * FROM _repl_log:41..=50;        -- catch-up: entries after a copy's position
DELETE _repl_log:..=$upto;              -- retention
```

A string id (`_repl_log:⟨42⟩`) sorts as text and puts `"100"` before `"42"`. `WHERE lsn > $x` on a field scans the table. Both are refused.

Postgres does not hold the log. The writer keeps the head and each copy’s position in memory and can rebuild both from the copies.

## Guarded write

Each write names the entry it follows. Each copy checks that against its own `_repl:state` and nothing else. A write carries two fences: `fence` is the entry’s own, stored on the log row and in `applied_fence`; `writer_fence` is the fence of the process sending it, checked against `_repl:state.fence`. For a live write they are equal. For catch-up, propagation, and a replay after a takeover, the entry keeps the fence it was created under while the current writer’s fence passes the guard.

```text
write(lsn, prev = lsn - 1, prev_fence, fence, writer_fence, tag, body)

BEGIN
  if state.fence > writer_fence                              THROW "fenced"
  if state.applied_lsn = lsn and state.applied_fence = fence
     and _repl_log:{lsn}.digest = $digest                 RETURN "already"   retry of the last write
  if state.applied_lsn = lsn and state.applied_fence = fence THROW "divergent" another body at this lsn
  if state.applied_lsn < prev                                THROW "gap at {applied_lsn}"
  if state.applied_lsn > prev                                THROW "divergent"
  if state.applied_fence != prev_fence                       THROW "divergent"
  <body>
  UPSERT _repl_log:{lsn} CONTENT { fence, tag, body, digest: $digest, at: $at }
  UPDATE _repl:state SET fence = writer_fence, applied_lsn = lsn, applied_fence = fence
COMMIT
```

`prev = 0` with `applied_lsn = 0` is the first entry of a set. The log row is an `UPSERT` so that a snapshot import followed by a replay does not fail on an id that is already there.

**Digest.** The writer computes `digest` from the body’s statements and parameters and binds it with the entry; `_repl_log` stores it. `already` requires it, so a second body sent at an lsn a copy already holds is `divergent`, never a silent drop (audit D2). **A body read back from a peer is data**: before a body read from a copy’s `_repl_log`, or from an export, is replayed or resent, the writer checks it. No statement names `_repl`, `_repl_log`, `_layout`, `_layout_item`, `_layout_commit`, or `_layout_rids`; logged DDL passes the `define()` rule; a body that does not parse fails the job and is never replayed empty. The guard is not the only check.

A copy that missed entry 41 refuses entry 42 and reports its own position. It asks nobody. When no write arrives, the copy does not learn it is behind and does not need to: every write reply and every probe returns its `applied_lsn`, and the writer compares that with the head.

**Body rule.** A body must give the same result on every copy, and the same result when applied twice. Ids are explicit. Time and random values are parameters, filled once by the writer. Writes replace rows (`UPSERT … CONTENT`, `DELETE` by id or id range), they do not increment. The layer refuses `rand::*`, `time::now()`, `CREATE` without an id, and `+=` / `-=`. Venus graph writes replace one doc’s rows and outbound edges. Search writes replace one doc’s rows. Both fit.

## Schema

A set’s schema is the `DEFINE` statements its owner returns from `schema(set)`, each with `IF NOT EXISTS` or `OVERWRITE` so it can run twice. Venus returns the graph schema for a graph set and the search schema for a shard set.

- **New copy.** `ensure(set)` creates the database, the `_repl` tables, and that schema before the copy takes its first entry or import. This covers a join with nothing to snapshot from, a refill onto a new set, a split’s new sets, and an epoch rebuild. A snapshot import carries the schema too; `ensure` still runs first.
- **Change.** A schema change on live sets is one guarded entry whose body is `define` operations, so every copy applies it at the same `lsn`. The owner’s `schema(set)` returns the new statements from the same release, so a copy built later gets them from `ensure`.
- The body builder’s `define(statement)` accepts only `DEFINE …` and `REMOVE …`. The body rule still applies.

Nothing else writes DDL to a copy.

## The layout

The layout is the other half of `crates/surrealastic`. It has no Venus types: no page, no doc, no hash of a field. The caller supplies an integer `key` already computed. Venus sets `key = hkey` ([Shards](#shards)).

A **database** in the layout is one **commit set** plus its shard sets. The commit set is one replica set and is not sharded. For a wiki, that set is the graph. Each shard set is its own replica set in the search pool. The layout stores `epoch`, `shard_count`, `shard_count_next`, `replica_count`, and `shard_ack` on `layout_db`.

```text
write(db, commit_body, items) → commit     commit is the commit set's lsn
read(db, query, min_commit?)  → rows, partial
lag(db)                       → per shard: commit head − cursor

Item { key: i64, item: string, tag: string, rids: [string], body, delete: bool }
shard = key % shard_count
```

| Field | Rule |
|---|---|
| `key` | Integer the caller computed. The record id of the item row and the shard rule. Venus: `hkey`. |
| `item` | The caller’s identity for that key. Venus: `doc_id`. Stored and compared, not parsed. |
| `tag` | Opaque. Stored, not read. Venus: the job id. |
| `rids` | The record ids or id ranges the body writes on a shard. Venus: that doc’s heading and mention id ranges. They remove an item from a shard without a field scan. |
| `body` | Shard statements, under the body rule. |
| `delete` | The item is gone. The layout deletes its stored `rids` on the shard and removes its row. |

Each shard database also keeps `_layout_rids:{key}`: the `rids` that shard last wrote for that item. A shard entry first deletes the ids in that row that the new version no longer lists, then writes the new body and the new list. A delete removes both lists and the row. This is how an item that shrinks loses its old rows without a field scan, and the lookup is on the shard's own data, so a replay gives the same result.

### Item table

The commit set’s database holds the **current** item for each key:

```surql
DEFINE TABLE _layout_item SCHEMAFULL;          -- id = key, an integer: _layout_item:4711
DEFINE FIELD item   ON _layout_item TYPE string;
DEFINE FIELD tag    ON _layout_item TYPE string;
DEFINE FIELD rids   ON _layout_item TYPE array<string>;
DEFINE FIELD body   ON _layout_item FLEXIBLE TYPE object;  -- statements + parameters
DEFINE FIELD commit ON _layout_item TYPE int;            -- commit lsn that last wrote this row
```

`body` is `FLEXIBLE`. Without that, a SCHEMAFULL object is stored empty and a refill writes no statements. `_repl_log.body` is `FLEXIBLE TYPE object` for the same reason: nested parameters have to survive the log row.

The same commit entry also upserts `_layout_commit:{lsn}` with `items`, a `FLEXIBLE` array of `{ key, item, tag, rids, delete }`. That row is the commit’s item list. It does not store `body`. A delete is an entry in it. The current `_layout_item` row is gone after the delete, so a later writer cannot rebuild the queue from that table alone. A refill or a replay that needs the body of key K at commit C reads it from `_repl_log:C`, from the `_layout_item` upsert in that entry, one read of the commit’s log row (audit D7, taken 2026-12-13). A queue row written before that date may still carry `body`; a read uses the stored body when it is there.

```surql
DEFINE TABLE _layout_commit SCHEMAFULL;             -- id = commit lsn
DEFINE FIELD items ON _layout_commit FLEXIBLE TYPE array;
```

The commit entry upserts or deletes the item rows in the same transaction as the graph body and the `_layout_commit` row. If `_layout_item:{key}` exists with a different `item`, the entry throws `key collision`, and the whole commit is not acked. With 63-bit keys this is not expected; it is refused rather than overwritten.

Ids are integers, so the table is read in key order by range (`_layout_item:$from..`), `REPL_CATCHUP_BATCH` rows at a time. A shard is filled from the current items, not from the history of the log.

### Shard cursor

Each shard database holds one row, `_layout:cursor`, with `commit` and `fence`: the highest commit that shard has applied, and that commit's fence. Every shard entry sets it in the same transaction as its items, so a copy’s cursor and its rows agree. The cursor is data, so it replicates with the entry and survives a snapshot. `_layout_commit` rows keep their commit's fence too. A commit a later writer discards and reissues at the same lsn is a different `(commit, fence)`: at `Layout::open`, a shard copy whose cursor names a commit past the head, or the head's lsn under another fence, applied a commit the commit set does not hold, and it is refilled. A cursor without a fence, or whose commit has left the commit set's log, is not judged. Read tokens stay numbers.

A cursor names a commit of one commit-set history. When every commit-set copy is wiped and the owner rebuilds it from lsn 1, the next `Layout::open` moves the layout to a new `epoch`: new, empty shard sets on the same nodes (database `{name}__e{epoch}`), written before `layout_db.epoch` moves, so readers switch in one step; the old epoch's databases and rows are removed after. A token from before reads as `behind`, because the new cursors start at 0. A new layout, whose shards hold nothing yet, does not move.

| Use | Rule |
|---|---|
| Queue | A shard’s pending commits are those after its cursor, up to the commit head. |
| Takeover | The new writer reads each shard’s cursor and applies `_layout_commit` from the next lsn through the commit head, in order. A delete is still in that list when the item row is already gone. |
| Behind the log | A cursor below the oldest retained commit entry: that shard is refilled. |
| Fresh read | `read(db, query, min_commit)` starts each shard read with `if _layout:cursor.commit < $min_commit THROW "behind"`. A copy that is behind fails over. A copy that answers and is short of `min_commit`, or no in-sync copy, lists the shard in `partial` with reason `behind`. A copy that does not answer uses the shard timeout and lists `timeout`. |
| Lag | `lag(db)` is the commit head minus each shard’s cursor. A pack may say that word search lags. |

### Refill

Used for a shard with no copy, a divergent shard copy, a shard behind the oldest retained commit entry, a split’s new sets, and an epoch rebuild. A shard copy that is only behind its other copy is caught up, not refilled:

1. Choose one commit-set copy that is `in_sync` at the writer's head, and read `L0 = applied_lsn` and its fence from the database that copy serves. Steps 3 and 4 read the same copy, and before the tail it must hold the writer's head (it is waited for), so a refill never mixes copies and never reads a tip the writer did not ack. A queue rebuild and a replay read the same way.
2. Every refill fills a second database on each copy's node and switches it in the same way as a [snapshot](#snapshot): a divergent copy, a copy that fell behind the log, and a shard with no rows yet. The live database keeps serving until the switch, so readers see the old rows, never a partly filled shard. When a refill fills every copy of a shard, it builds all of them first and switches them in one lease-fenced Postgres transaction; a copy that fails to build drops every second database and leaves the live ones. Each built database ends with `_repl:state` at the shard head and a `base` checkpoint row there. An item deleted before `L0` has no row left to delete it by, so the fill replaces that copy's data.
3. Read `_layout_item` by key range. Keep the items whose `key` lands on the target shard. Write them as shard entries within `REPL_ENTRY_DOCS` and `REPL_ENTRY_BYTES`. The last one sets the cursor to `L0`.
4. Apply the commits after `L0` from `_layout_commit`. The body of an item that the queue row does not store is read from that commit’s `_repl_log` row (audit D7). An empty item list for this shard still sets the cursor.
5. Live applies to the shard while it is refilled. A refill of every copy holds the shard's apply lock: a write queues its commit for the shard, and the pump applies the queued commits the fill did not cover, in order, afterwards. A refill of one copy runs inside the writer's own repairs, so it cannot hold that lock. It reads the shard position before step 1's tail, and a copy whose position is below the head after the switch is `lagging` and catches up from the other copy's log.

Rows read after `L0` may already hold a later version. Applying the commits after `L0` over them is safe: bodies replace rows, so the shard ends at the same state as the commit set. One pass over the items fills every new set of a split.

## Write path

```mermaid
sequenceDiagram
  participant V as Venus (owner)
  participant L as surrealastic layout
  participant G as graph commit set
  participant S as search copies of shard s

  V->>L: write(commit_body, items)
  L->>G: entry n: commit_body and the _layout_item rows
  G-->>L: acked
  L-->>V: commit n
  par every shard set, ack 1
    L->>S: entry m: items for s, or only the cursor
  end
  Note over L,S: a shard that cannot ack stays queued; V is not called again
```

1. **Commit.** One entry on the commit set: the graph body (pages, headings, mentions, outbound edges) and the `_layout_item` upserts and deletes for the items. Acked on 2 of 3. A job over `REPL_ENTRY_DOCS` (256) items or `REPL_ENTRY_BYTES` (4 MiB) is several entries, each a commit of its own, cut at item boundaries; the whole job is checked first (`key collision`, item ids). Each entry is fanned out to the shards as soon as it acks, so a later entry that fails leaves the shards behind, never missing an acked one (audit D3). Not acked (or `key collision`): the call fails, and nothing is sent to a shard for that entry.
2. **Return.** The caller receives `commit`. It does not learn which shard lagged.
3. **Apply.** The layout groups items by `shard = key % shard_count`. While `shard_count_next` is set, each item also goes to `key % shard_count_next`. Every shard gets an entry for that commit, including a shard with no items: that entry only sets `_layout:cursor`, so lag and a fresh read mean this commit. A shard that has items gets one entry per pack, at most `REPL_ENTRY_DOCS` (256) items or `REPL_ENTRY_BYTES` (4 MiB), and the last pack sets the cursor. The shard sets are applied together. Acked on 1.
4. **Queue.** A shard with no acking copy keeps that commit queued, behind any earlier queued commits; they apply in commit order. When a copy is up, the layout applies them. The commit set is not written again. The queue is the writer’s memory. A new writer rebuilds it from `_layout_commit` after each [shard cursor](#shard-cursor). A shard entry that every copy refuses is not a refusal: the body is bad for that shard’s schema, and retrying it would hold the whole shard behind it. The commit is parked in that shard’s dead-letter list with the reason, the set is yellow, later commits keep applying, and a refill skips a parked item. Word search lacks that item until an operator acts on the list (audit D6).

Fan-out inside one set is parallel across its copies. **One write in flight per copy**, in `lsn` order: entry `n + 1` goes to a copy after that copy answered `n`. A copy more than `REPL_LAG_MAX` (64) entries or 1 s behind the head leaves the live stream, becomes `lagging`, and is filled by [catch-up](#catch-up).

The ack waits for the `ack`-th fastest copy, not the slowest. Postgres is written only when a copy changes state. The shard cursor is how a read knows the projection has caught up. Venus does not write `page.search_error`, and it does not stamp `page.search_sha` from a shard ack.

#### When a write does not reach ack

The caller is given `Ok(lsn)` only when `ack` copies have committed that entry. A slower copy may still be inside its transaction when the call returns. That commit is the same lsn.

**The body can still land.** At least one copy has committed, fewer than `ack` have, and every miss is transport or a copy that is only behind. That lsn stays the head and stays occupied by that body. The writer resends the same entry. A copy that already has it answers `already`. The caller does not submit another body for that job while the lsn is occupied. Catch-up of this entry is what reaches `ack`.

**The outcome is unknown.** No copy has answered and the entry has left the socket to at least one copy: a timeout after the send, a reset, a copy that went quiet. That is not a rollback, because a copy may still be inside its transaction and commit it. The lsn stays the head and stays occupied by that body, and the writer resends the same entry until `ack` copies hold it. The head moves back only when every target answered with a body rejection. A lane’s send timeout starts when its query is sent, not when the entry was queued, and it aborts the apply it timed out on, so a late commit is seen by the resend and never met by a second body at the same lsn (audit D1, [guarded write](#guarded-write)).

**A copy refuses a body another copy committed.** Every copy checked the same `(prev, prev_fence)`, and a body gives the same result on every copy ([body rule](#guarded-write)). So the entry is sound, and the copy that refused it does not hold the state its log claims. That copy becomes `refused` and is [repaired](#refused-body). The copies that committed are kept and never restored to `prev`. The lsn stays the head and stays occupied by that body. When the copies left cannot meet `ack`, the call waits, as a graph write waits for a second in-sync copy. It returns `Ok(lsn)` once the repaired copy holds the entry. A resource error (disk full, memory, transaction size) is not a refusal: that copy is `lagging` and retried with backoff.

**Every copy rejected the body, and a later lsn is already issued.** The head moves back only when this lsn is still the tip. A newer entry has already taken the next lsn, so a rollback would leave a hole: every copy answers `gap` on the successor, and no `_repl_log` row exists to fill it. The writer commits an empty entry at this same lsn (`prev` unchanged, empty body, tag `hole`) on `ack` copies, then resends the successors already issued. The caller of the failed body still receives that error. `lost` ignores the tag `hole`. An empty entry is used only when no copy committed the original body and every copy answered with a rejection. An engine or I/O error (a reset, a memory threshold, a read-only disk) is a resource error, not a rejection: that copy is `lagging`, the entry stays occupied, and the unknown case above applies.

A process that dies while an lsn is occupied leaves the choice to [takeover](#writer-takeover). On a graph set the entry is propagated when it is the tip of the reference just chosen, and that happens before any new lsn. It is discarded, and the job runs again from `lost`, when the majority that can still ack does not contain it. On a shard set `ack` is 1, so the copy that committed holds an acked entry, and the other copy is caught up from it.

### Protocol

| Path | Transport |
|---|---|
| Live writes | SurrealDB **WebSocket** RPC, crate `surrealdb` `protocol-ws`. One gated connection per node per process, signed in once. Each script starts with `USE NS … DB`, per-connection session state, so live entries to a node are one at a time: a node’s live-entry throughput is one entry per entry latency, whatever the number of wikis. Nothing else shares that connection. Bodies are bound parameters. |
| Catch-up range reads, refill and `_layout_commit` page reads, retention, the row check, router reads | The same RPC on a small pool of maintenance connections per node. A maintenance read never delays a live entry. A lane’s timeout starts when its query is sent. A read timeout ejects the node for routing only; it never drops the connection the writers use (audit D4). |
| Snapshot | HTTP `GET /export` from the source copy, `POST /import` into the empty copy |
| Probe | HTTP `GET /health`, plus a one-row read of `_repl:state` |
| Map and leases | Postgres, plus `LISTEN repl_map` |

No gRPC. No second port on a SurrealDB node. TLS (`rustls`) when a node is on another host. No compression: an entry is at most 4 MiB, and on one host compression costs more CPU than it saves.

## Catch-up

The writer is the only process that moves entries between copies. It reads a range from an in-sync copy and writes it to the lagging one. Copies never connect to each other.

```mermaid
sequenceDiagram
  participant W as venus-graph (writer lease)
  participant A as copy A (in sync, at 50)
  participant B as copy B (at 40)

  W->>B: entry 51, prev 50
  B-->>W: gap at 40
  Note over W: B lagging; live writes skip it
  W->>A: SELECT * FROM _repl_log:41..=50
  A-->>W: entries 41..50
  loop in lsn order
    W->>B: entry 41 (prev 40) … entry 50 (prev 49)
  end
  W->>B: entry 51, prev 50
  B-->>W: OK at 51
  Note over W: B in_sync
```

Live writes and catch-up for one set run on that set’s queue in the writer, so a backfill and a new write never race. Each backfilled entry is the same guarded transaction, sent with its own `fence` and the current `writer_fence`. A repeat is `already`. An out-of-order entry is a `gap`.

Catch-up reads at most `REPL_CATCHUP_BATCH` (500) entries per range read, on the maintenance connection, so a range read never holds up a live entry ([protocol](#protocol)). A body read from the source copy is checked before it is replayed ([guarded write](#guarded-write)).

## Snapshot

Used when a copy is empty and the source is more than `REPL_CATCHUP_BATCH` (500) ahead, when a `joining` copy's source is past 0, when a copy is behind the oldest retained log entry, and when a copy is divergent. An empty copy that is not `joining`, and whose source is at most one batch ahead, is replayed from 1 even while that row is retained (audit D13, taken 2026-12-13).

1. On the source copy (in sync), read `L0 = applied_lsn` and its `applied_fence` from the database that copy serves.
2. `GET /export` of that database from the source. On a commit set, `lost` reads the target's extra tail here, while that tail is still on the live database.
3. Create a second database on the target node, `{repl_set.database}__{node}__f{fence}` with this writer's fence (with a `b` suffix when the copy already serves that name). The name the copy serves is read from Postgres, not the writer's memory. A writer that lost the lease builds under its older fence, so it never removes a name that a later writer serves or is building. Before it creates the name, the build removes this copy's databases from an older fence, other than the one it serves: a crashed build, or a previous database whose removal failed. One process rebuilds one copy at a time: a rebuild holds that copy's lock from reading the name it serves through the removal of the previous database, so a snapshot and a refill of the same copy never pick the same name. `POST /import` the export into it. The live database is not removed.
4. On the new database, set `_repl:state` to `applied_lsn = L0`, `applied_fence` from step 1, current `fence`.
5. Switch `repl_copy.database` to the new name only while this process still holds the lease: `holder`, `fence`, and `lease_until > now()`. Zero rows drops the new database and leaves the live one. A successful switch removes the previous database on that node.
6. Catch up from `L0` on the database the switch published.

The export may be taken while writes continue, so it can hold effects past `L0`. Replaying entries after `L0` over it is safe because every body gives the same result when applied twice. This is a base backup plus log replay, as in PostgreSQL.

At most `REPL_MAX_BUILDS_PER_NODE` (2) builds (snapshots and refills) run into one node at once, across every process: each holds a row in `repl_build` while it imports, renewed every third of the lease, and a crashed holder's row frees itself when it expires. A build takes its copy's lock before a slot, and never a lock while it holds a slot, so slot holders always finish.

## Writer takeover

The writer process holds no data. Every log is on its copies. When the lease moves:

1. The new process claims lease `writer:{workspace_id}`. Postgres returns a higher `fence`.
2. For each set it reads `_repl:state` from copies: `copies − ack + 1` of them when `ack > 1` (a **majority** for a graph set), else **every reachable** copy (a search set). The read set is formed from copies that are not `joining` and that hold a `_repl:state` row: a `joining` copy has never been part of an ack quorum, so it cannot be one of the copies whose overlap makes the reference safe, and an empty copy counts only when every configured copy answers empty (a new set, or every copy wiped) (audit D15). Fewer than that reachable: that set’s writes wait. The claim still returns: `serve` starts the router and the monitor first and opens workspaces side by side, and a set short of its majority waits with its writes gated (no head is chosen and no lsn is issued until the majority is read and fenced), while reads, probes, and the other workspaces continue (audit D11). On an `ack` 1 set, a copy that does not answer (a refused connection or a timeout alike) is **unseen**: it may hold the only acked tip, so no new lsn is issued until it answers, or until its node is down (`REPL_DOWN_MS`, 10 s without an answer, the writer's own rule until the monitor of [failure detection](#failure-detection) gives one) while another copy is a target. Then it is `lagging` and is checked for divergence when it returns. A state read that timed out is not an answered-empty read: while a live member's read is outstanding, the claim does not conclude that the set restarted, and it does not elect head 0 from the empty answers of `joining` copies. Once that node has been down for `REPL_DOWN_MS` and every remaining answer is empty, the restart is the case [a majority that read empty](#writer-takeover) already covers (audit D17, taken 2026-12-21). A catch-up that returns at `applied 0` with the head still 0 leaves the copy `joining`; `in_sync` is for a copy a fill gave rows. The unseen escape counts another target only when that copy is `in_sync` above lsn 0 and holds a `_repl:state` row. A set none of whose copies answers within `REPL_DOWN_MS` is claimed anyway with every copy unseen: the claim returns, and that set's writes wait instead.
3. It stores that fence on each copy in the read set before it appends any data entry and before it chooses the reference. The write touches one row and adds no log entry:

```surql
UPDATE _repl:state SET fence = $fence WHERE applied_lsn = $seen AND fence < $fence;
```

   `$seen` is the `applied_lsn` just read. Zero rows means the row moved: read it again. A late commit from the dead process updates this same row, so it either lands before the fence write and shows up in the re-read, or it conflicts with the fence write and aborts. Repeat until every copy in the read set has `fence` equal to the new fence and `applied_lsn` unchanged since that write.
4. For a graph set, the copy with the highest `(applied_lsn, applied_fence)` in that stable majority is the **reference**. It holds every acked entry, because any majority overlaps any acknowledged pair. A `joining` copy is never the reference, and a copy with a `_repl:state` row is preferred over one without. Propagate its last entry to the other copies before any new lsn, when that entry is the tip just chosen and no different successor has been written. An entry that this majority does not contain stays off the reference. The copy that has it is divergent. Taking it as the tip would let one copy override the two that `ack` required, and a caller that was never given `Ok` would run the job again on top of that body.
5. For a search shard, `ack` is 1, so one copy’s commit is the acknowledgement, and the commit set already holds the item. Every shard entry follows an acked commit, so a copy whose log is a prefix of the other copy’s log is only behind, and it is caught up from that copy’s `_repl_log`. Two copies that hold a different `(lsn, fence)` at the same `lsn` are divergent: the writer continues from the copy that can still ack, and the other copy is emptied and refilled from `_layout_item` and `_layout_commit`. Its `_repl_log` is not copied anywhere: that log can be a projection the commit set has already replaced.
6. Graph copies that are behind the reference are caught up from its `_repl_log`. A shard copy that is behind the commit head is then brought forward from `_layout_commit` after its cursor. On a set that is not a shard, the claim returns once `ack` copies hold the head: a divergent copy is snapshotted, and a copy that is behind is caught up, in the background, retried until it is back. Health is yellow meanwhile. A shard's divergent copies are refilled after the claim too; its catch-ups stay in the claim, because abandoning a dead reference's tip depends on them.
7. New entries continue from the reference’s head. Their fence is the one already stored. The old process, if it is still alive, fails the guard with `fenced`. Its layout stops with it: every background task of a layout whose writer is `fenced` exits, every map write it could still attempt (copy state, a `joining` row, a copy removal, a database drop) is fenced on `repl_lease` and changes nothing, and `serve` drops the layout and claims that workspace again on a backoff ([replacement and join](#replacement-and-join), audit D10).

A `lagging` copy is never chosen as the reference while a quorum of others answers.

**A majority that read empty.** When every configured copy answered empty, the set restarts at lsn 0 (a new set, or every copy wiped). A configured copy outside that read set whose Postgres `applied_lsn` is above 0 is a **survivor**: it is marked `failed` with reason `survivor` the moment it answers, is never a write target, a catch-up source, or a rebuild target, and the writer logs one line telling the operator how to export it before anything else happens to it. The set runs on the empty majority meanwhile. Two wiped copies with the third merely slow do not reach this: their read set is not all empty, so the claim waits for the third copy. A survivor is never rebuilt from an empty reference. The entries it holds were acked when the other copies were alive, and the layer is the only thing left that could destroy them (audit D8).

## Divergence

A copy can hold an entry that no one else has: the old writer sent it, that one copy committed, and the write was never acked. Propagate it when it is the last entry of the reference just chosen, and do that before any new lsn. Leave it divergent when the copies that can still meet `ack` without it do not contain it. The copy’s next write then fails the guard (`applied_lsn > prev`, or the fence at `prev` differs).

A divergent graph copy is rebuilt by [snapshot](#snapshot) from the reference. Before that rebuild, the writer reads the copy’s entries past the common point and passes their `tag`s, with the item ids those commits name (read from `_layout_commit` on that copy past the common point, paged), to `lost(set, tags, items)`. The owner re-runs those jobs as a new lsn after the extra tail is outside the reference, so both bodies are not in the log. For Venus a tag names the workspace only, so the item ids are what names the work: `requeue` merges them into `graph_jobs.dirty_doc_ids`, deduplicated, and keeps a non-empty `wiki_sha`; `serve` does not delete a re-queued row that names docs without projecting them (audit D16). The tag `hole` is not passed to `lost`. A tag names work to re-derive from the current source (for Venus, the doc at git HEAD), not a saved input to replay: a later job for the same doc may already have committed, and replaying the old input would move the doc backwards. A re-run is idempotent (review L4).

A divergent shard copy is rebuilt from the commit set, not from its other copy and not from another shard. The layout empties it and refills it from `_layout_item` and `_layout_commit`. The owner is not called. One shard commit was enough to acknowledge the write, and the item is already on the commit set, so the projection comes back from there. Copying the divergent copy’s `_repl_log` onto the other copy would install a projection the commit set may already have replaced. A shard copy that is only behind is not divergent; it is caught up from the other copy’s `_repl_log`. When that log no longer reaches it, it is snapshotted from its other copy, which holds the same projection: one export and import instead of a full item-table read. The rule is by cause: divergent is refilled from the commit set, only behind is caught up or snapshotted from the other copy.

### Refused body

A copy is `refused` when its transaction failed on a body that another copy committed from the same `prev`, with an error that is neither a guard reply, a transport error, a resource error, nor a known transient engine error (a transaction conflict, a cancelled transaction, a timeout, a server starting or stopping: those are resent with a backoff), and the same entry fails again on one resend. A single failure is not a refusal: an error the classifier does not know must not cost the copy a rebuild, or `failed` for good when it repeats after one. Its log matches the other copy’s, but its data or schema does not. The writer does not resend to it, and reads skip it. The writer repairs it, cheapest check first:

1. **Version.** Compare the SurrealDB version with a copy that committed. When they differ, the copy is `failed`, and nothing is rebuilt, because a rebuild would refuse the same body.
2. **Schema.** Run `ensure` on every copy of the set, then compare normalized `INFO FOR DB` on the refused copy with a copy that committed. When `ensure` changed the refused copy, resend the entry once. If it applies, the copy catches up and is `in_sync`. No rebuild.
3. **Data.** Otherwise the copy is divergent in its rows. A shard copy is emptied and refilled from the commit set. Any other copy is rebuilt by [snapshot](#snapshot) from a copy that committed. `lost` is not called: the refused copy’s log has no entry the reference lacks.
4. **Refused again.** A rebuilt copy that refuses the same entry again is `failed`. The cause is the node, not the data. The writer stops sending to it, and the monitor and placement handle it as a lost copy.

Logs that match do not prove rows match: a manual edit, a schema change outside the log, or an engine difference can leave them apart. Every `REPL_VERIFY_MS` (30 s) the layout's probe compares each set's in-sync copies with a reference copy: for every data table, the row count and the first 50 rows by id, only while both copies stay at the same `(applied_lsn, applied_fence)` (a check that sees either move is dropped). `_repl_log` and `_layout_commit` are logs that retention trims copy by copy and are not compared. A copy that differs is `failed` as `divergent` and rebuilt (refilled, for a shard). An engine upgrade rolls one node at a time: while a node's version differs, a copy that refuses on it is `failed` as `version` and not rebuilt (a rebuild would refuse the same body); once the versions match again, the next claim or row check rebuilds it (review L3, D15).

Every copy refusing the same body is not a refusal. The body is bad: the caller receives the error, and the head rolls back or the lsn becomes a `hole`. On a shard set the caller is the layout, not the owner: the commit is parked on that shard instead ([write path](#write-path)), and the set is yellow until an operator acts.

A `failed` copy records why in `repl_copy.reason`: `divergent` (its log or rows disagree with the reference), `version` (step 1), `refused_again` (step 4), or `survivor` ([writer takeover](#writer-takeover): it holds acked entries the new majority lacks, and is left for the operator). A copy that leaves `failed` loses its reason. A writer that claims the lease repairs what the previous writer left, without holding the claim: a `refused` copy goes through this ladder again with the entry at its `applied_lsn + 1` from the reference, resent under the new writer's fence; a copy `failed` as `divergent` is refilled (shard) or snapshotted. A copy `failed` as `version` or `refused_again` is left for the monitor and placement; a `survivor` is left for the operator.

## Log retention

The writer deletes log entries every copy of the set has applied, keeping that tip row so a later claim can still compare it, and entries past `REPL_LOG_RETAIN` (beyond the newest 1M entries) or `REPL_LOG_RETAIN_SECS` (older than 24 h), whichever limit is hit first. A limit that has passed the tip deletes that row too. A copy that is down longer than that returns through a snapshot, not a replay. A running catch-up, snapshot, refill, or replay pins the first entry it still reads, and retention does not delete at or above a live pin, so a large copy on a busy set still comes back. A pin ends with its job, or after twice `REPL_LOG_RETAIN_SECS` (at least ten minutes), so a stuck job cannot hold the log forever; retention logs when a pin holds it back.

A graph commit set’s `_repl_log` is not trimmed before step 14: a point-in-time restore needs the log from the oldest kept backup's `L0` on, and until step 14 there is no backup to anchor that, so every graph entry stays (`trim_graph` is off in `venus-graph serve`). `_layout_commit` on a graph commit set is trimmed by its own floor (below) like any other commit set, and counts toward the size alert: a point-in-time restore replays the log, never the queue (audit D9). The log grows by commits per day × average entry size (a commit's body plus its `_layout_item` rows). Each retention run checks the log's length in memory: past `REPL_LOG_ALERT` entries (5M) the writer logs one alert, and again only after the log drops back under it; the operator decides. Once step 14 keeps backups, a graph set's floor is also the oldest kept backup's `L0`, and archived ranges can go. A range delete returns disk only when RocksDB compacts that key range; retention does not force a compaction (review L2, D14).

Graph sets archive each range to object storage before deleting it. Search sets do not archive.

`_layout_commit` is the shards' queue, so it has its own floor: the lowest shard cursor, bounded by the same `REPL_LOG_RETAIN` / `REPL_LOG_RETAIN_SECS` limits and never past what the graph copies applied. A short search outage, or a writer restart during one, replays the queue. Replaying a queued commit reads each item body from `_repl_log` at that lsn (audit D7), so a log trim must not delete an lsn that still has a `_layout_commit` row. On a search commit set the log is deleted only through that same queue floor. A claim of the commit set, before the layout has read the shard cursors, does not know the floor: it trims `_layout_commit` only by the limits and leaves `_repl_log` in place, so the restart still finds those bodies. A graph commit set does not trim `_repl_log` until step 14, and its queue floor is lower, so a retained queue row’s log row stays. Step 14’s archive trim keeps the same rule: the log floor does not pass the oldest `_layout_commit` row. A shard down past the limits is the only one whose rows go: its cursor is then below the oldest `_layout_commit` row, and it is refilled from `_layout_item` ([Refill](#refill)). The log is never replayed from 1 to fill a shard.

## Backups

| What | How | Restores |
|---|---|---|
| Graph set, nightly | `GET /export` from one in-sync copy, with its `L0`, to object storage | A whole wiki graph, including model edges |
| Graph log archive | Ranges removed by retention | With the nightly export: point-in-time restore |
| Search | None | Rebuilt from the graph |

Restore is a snapshot import from the backup, then a replay from the archive up to the chosen `lsn`.

## Read path

1. **Map.** The router keeps `repl_set`, `repl_node`, `repl_copy`, and `layout_db` in memory. A change sends `NOTIFY repl_map`. The router also reloads every 30 s. A dropped notify connection backs off and connects again. A failed reload keeps the old map. Postgres being down does not stop reads. The last router drop stops that task.
2. **Pick.** Candidates are `in_sync` copies on nodes that are `up` (else `suspect`). Pick two at random and use the one with fewer requests in flight. A tie goes to the lower recent latency.
3. **Hedge.** `REPL_SPECULATIVE` is `hedge` (default) or `failover`. In `hedge`, if that copy has not answered after its p95 latency (floor `REPL_HEDGE_FLOOR_MS`, 20 ms), send the same read to another candidate. The first answer wins. One hedge per set per request. A hedge that fails ejects only that copy and leaves the first copy running. In `failover`, the second copy is sent only after the first returns an error.
4. **Fail over.** A connection error or a timeout tries the next candidate in the same request. The router ejects that node locally for 5 s. It does not write Postgres. A statement the database rejects is returned as that error, and the node stays eligible. `behind` stays the cursor and `applied_lsn` check. Every SurrealDB node starts with `--strict`, so a `USE` of a missing database is an error and the engine answers `The database '…' does not exist`. The router classifies that sentence as a link failure and fails the read over. The `-init` services and a copy's build create the database before any statement names it (audit D18, taken 2026-12-21).
5. **Fresh read.** A caller may send `min_lsn`. The read starts with `if _repl:state.applied_lsn < $min_lsn THROW "behind"`, and a copy that is behind fails over to the next.
6. **Unacked entries.** A read can see an entry that committed on fewer than `ack` copies: the writer died before the ack, and that copy is still `in_sync`. The next writer's claim does not take that entry (the read set's reference does not hold it), discards it with the copy's rebuild, and on a commit set reports its tag to `lost`, so the owner re-runs that job. Until then, and only during a writer failure, a graph read may show a job that later disappears and comes back as a re-run. Packs already tolerate a re-run. There is no acked watermark on reads: SurrealDB cannot read as of an lsn, so it would guard only `min_lsn` reads (review M9, D12).

For `@@`:

6. With no key, each search set returns its top `k + offset` by `search::score`. The sets start together, and each has its own `SEARCH_SHARD_TIMEOUT_MS` (2 s). Arrivals are merged as they settle. A set that does not answer is listed in `partial` with reason `timeout` and does not add its timeout onto the next set. With a key, only the set `key % shard_count` is read; the other sets are not dialed and are not listed in `partial`. The router removes duplicate record ids and cuts. A copy that answers and whose cursor is short of `min_commit`, or no in-sync copy, is listed with reason `behind`. During a split, the count in that modulo is the current `shard_count` (reads stay on it until the flip).
7. **Hydrate.** One batched read of the graph set, budget `SEARCH_HYDRATE_MS` (100 ms). The hit matches the graph record by its record id ([heading keys](./search-scale/heading-keys.md)): a heading is `heading:[docId, blockId]`. A hit whose record is gone is dropped. An empty page title stays on the hit. When no graph copy answers, hits are built from search rows (title, `git_path`, heading text, `block_id`) and marked `unverified`.

Packs read any in-sync graph copy, with `min_lsn` set to the job that produced them when they must see it. Word search in a pack passes that job’s commit as `min_commit`. The pack says word search lags when the commit head the writer already has is above a shard cursor it has applied. A shard whose cursor is unknown, including a copy that does not answer, does not mark the pack lagging. That check does not read Postgres.

Scores are per shard. A new wiki has one shard, so its scores are comparable. BM25 scores a term 0 when it appears in half or more rows of that copy.

## Placement

Nodes belong to a **pool**: `graph` or `search`. Pools are separate processes, which is why the graph and search were split. Each set has `copies` homes in its pool, chosen by **rendezvous** (highest random weight) hashing. The rule is defined for every N:

```text
members  = repl_node rows in this pool with state not draining or removed     (down nodes stay members)
u(node)  = (xxh3_64(set_id ‖ ":" ‖ node_id) + 1) / 2^64
score    = -weight(node) / ln(u(node))                              weight defaults to 1
ranked   = members by score descending, node_id ascending on a tie
homes    = walk ranked; skip a node whose zone is already a home of this set;
           stop at copies homes
```

`set_id` is `graph:{workspace_id}` or `search:{workspace_id}:{epoch}:{shard}`.

- Copies of one set are in distinct zones, so on distinct nodes. Production zone is the host. Dev zone is the container (`zone = node_id`).
- Fewer zones than `copies` places fewer copies. That set is **yellow**. Two copies are never stacked.
- Each set ranks the nodes differently, so all wikis spread over all nodes of a pool.
- A node joining takes a copy of a set only where it enters that set’s top `copies`: about `copies / N` of all copies. No other copy moves.
- A node leaving moves only its own copies, each to the next node in that set’s ranking.
- `weight` sizes a node. A node with weight 2 gets about twice the copies.
- `copies` must be ≤ the zones in the pool.

| Pool | N | Copies | Where |
|---|---|---|---|
| search | 2 | 2 | Both nodes hold both shards. **This board.** |
| search | 3 | 2 | Two of three nodes per shard. **HA default.** |
| search | 3 | 3 | All three nodes. `replica_count = 2`, not the default. |
| graph | 1 | 1 | Dev. |
| graph | 3 | 3 | Every wiki graph on all three. HA. |
| graph | 9 | 3 | Three of nine per wiki, spread across all wikis. |

A wiki graph is one set and is not sharded: traversal needs the whole wiki in one database. Many wikis spread over many graph nodes.

Tests read homes from `repl_copy`. They do not hardcode which nodes a set lands on.

### Replacement and join

A `down` node keeps its homes for `REPL_REALLOCATE_DELAY_MS` (60 s). Writes continue on the other copies. A restart inside the delay is a catch-up, not a copy.

After the delay, the writer walks the ranking past the homes and places a `joining` copy on the next node that is not `down`, not draining, and in a zone the set does not already use. It is filled by snapshot from an in-sync copy whenever the source is past 0, then catch-up of the tail (audit D13). When the original home is back and `in_sync`, the replacement is removed. When an operator removes the dead node (state `removed`), the replacement is already the next home and stays; nothing else moves.

A removed node keeps its row with state `removed`, so its `node_id` is never handed out again.

In `crates/surrealastic` each layout runs this placement for its own sets (`REPL_PLACE`, on by default): on every `repl_map` change, and on the probe timer while a node is `down`. A wanted node without a copy gets a `joining` row, filled by snapshot from an in-sync copy whenever the source is past 0, then catch-up of the tail (audit D13); a `joining` copy is never a catch-up source. A copy that is not wanted is removed (row, then database, best effort) only when every wanted node that is not a replaced home holds an `in_sync` copy, and never a set's last copy. A copy on a `draining` node is removed only when a successor exists: the wanted homes still hold `set.copies` `in_sync` copies once it is gone. With fewer zones than `copies` left (two of three search nodes drained at `copies = 2`; one of three graph nodes drained at `copies = 3` with no fourth), the copy stays on the draining node, the node stays `draining`, and the writer logs one warning per set; an operator who wants the node out anyway uses `remove_node` (audit D12). A layout whose writer lost the lease stops: its tasks exit on `is_stopped()`, and the map writes placement and probe could still make (copy state, a `joining` row, a copy removal, a database drop) are fenced on `repl_lease`, so a stopped writer changes no row and drops no database (audit D10). The monitor marks a `draining` node that holds no copy `removed`. Operators call `Cluster::join_node`, `drain_node`, and `remove_node`; `add_node` with an id that has a row is refused.

The dev shape seeds nodes `0`, `1`, and `2` (and `4` and `5` when `GRAPH_COPIES` is above 1) only under `VENUS_GRAPH_DEV_SHAPE`, or when `repl_node` is empty, or when pool `graph` holds no node but the dev shape's. Join the first graph node before the first `serve` start. A deployment that joins only search nodes first still finds pool `graph` empty of a real node, and the shape seeds node 0 (audit D19, taken 2026-12-21).

Join a node:

1. Start the process with its own volume, cap, pool, and zone. `GET /health` is 200.
2. Insert `repl_node` with the next `node_id` from the sequence `repl_node_seq` (never reused; an id that has a row is refused), pool, url, zone, weight. `NOTIFY repl_map`.
3. Each writer recomputes its homes. Where the new node is now a home, it inserts a `joining` copy, fills it by snapshot and catch-up, and marks it `in_sync`.
4. Then it removes the copy that dropped out of that set’s homes and drops its database.

Reads ignore `joining`, `lagging`, `refused`, and `failed`. A copy is removed only after its successor is `in_sync`.

## Shards

```text
hkey  = (uint64 big-endian of sha256(doc_id as UTF-8)[0..8]) >> 1
key   = hkey
shard = key % shard_count
```

`hkey` is 63 bits so it fits SurrealDB `int` and stays non-negative under `%`. Venus stores it on the graph page and passes it as the item `key`. The layout does not hash a field. For a Venus item, `shard = hkey % shard_count`. Never the node count, never the git path. The same `doc_id` stays on the same shard while `shard_count` is the same.

| Setting | Value |
|---|---|
| New wiki | `shard_count = 1`. One query hop, one set of term statistics. |
| This board | `shard_count = 2`, so merge and placement are exercised. |
| Split trigger | A shard copy over 2 GB, or over 500k headings, or its `@@` p95 over `SEARCH_P95_TARGET_MS`. Checked by the writer’s 30 s sweep. |
| Cap | 64 shards per wiki |

**Split** doubles: `c → 2c`. Old shard `s` keeps its set and keeps the items where `key % 2c = s`. Only new sets `s + c` are built. Half the rows move.

1. Set `shard_count_next = 2c`. Create the new sets on their rendezvous homes. Fill them in one [refill](#refill) pass over `_layout_item`: set `s + c` takes the items whose `key % 2c = s + c`.
2. Live writes apply to both groupings. Reads stay on `c`.
3. When every new set has an in-sync copy whose cursor is at the commit head, flip in one Postgres transaction: `shard_count = 2c`, `shard_count_next = null`.
4. One entry per old set deletes the items where `key % 2c ≠ s`, by the `rids` stored in `_layout_item`. Until then the router removes duplicate ids at merge.

**Rebuild** is any other change, including a shrink. It increments `epoch`, which makes new sets, fills them by a refill pass over `_layout_item`, applies live writes to both epochs, flips, then drops the old epoch. The owner is not called.

A sibling shard is not a split source and not a copy.

## Failure detection

The monitor holds lease `monitor` (10 s, renewed every 3 s). Any `venus-graph` process can take it over.

| Signal | Rule |
|---|---|
| Probe | Every `REPL_PROBE_MS` (1 s): `GET /health` and a one-row read of `_repl:state` in one database on that node. |
| `up` → `suspect` | 3 missed probes. Routers prefer other copies. Nothing moves. |
| `suspect` → `down` | `REPL_DOWN_MS` (10 s) without a good probe. Writers stop sending to that node’s copies and mark them `lagging`. The replacement delay starts. |
| → `up` | First good probe. Its lagging copies start catch-up. |
| `draining` | Set by an operator. Copies move off, then the node is `removed`; a copy stays when no successor can keep its set at `copies` ([replacement and join](#replacement-and-join), audit D12). |
| `removed` | Final. Not a member. The row stays so the `node_id` is never reused. |
| Router errors | Eject the node locally for 5 s. No Postgres write. |
| Writer errors | `gap`, timeout, or a resource error: that copy `lagging`. `divergent`: that copy is resynced. A body another copy committed: that copy `refused`, then [repaired](#refused-body). `fenced`: this process lost the lease and stops, layout included ([writer takeover](#writer-takeover)). |

Node state is written by one monitor, only while it holds lease `monitor`; it never writes copy state or data. Writers follow `NOTIFY repl_map`: a node that turns `down` has its copies marked `lagging`, and they get no entries and no catch-up even if this writer's own probe still reaches the node. A node back to `up` starts their catch-up at once. A catch-up running when its node turns `down` stops at its next batch and leaves the copy `lagging`. A writer whose own probe has reached a node for `REPL_DOWN_MS` while its row still says `down` (no monitor is correcting it) treats it as up again; the row stays the monitor's. The replacement delay counts from `repl_node.state_at`, so a new writer does not restart it. Copy state is written by that wiki’s writer, and so is membership (a `joining` row, a copy removal, a database drop); each write is fenced on its lease, and a copy removed under one lease is dropped only under the fence that removed it. Positions (`applied_lsn`) come from write replies, catch-up, and a sweep every `REPL_SWEEP_MS` (30 s): a copy written since the last sweep stores the position its replies gave, any other copy is read from its own `_repl:state`, and `repl_copy.applied_lsn` is written only when it changed.

| Health | Meaning |
|---|---|
| **Green** | Every set has `copies` in-sync copies on `up` nodes. |
| **Yellow** | Every set can still ack (graph: 2 in sync; search: 1). Some have fewer than `copies`, or a shard holds a parked commit ([write path](#write-path)). |
| **Red** | A set cannot ack. Graph: writes wait, reads continue from any in-sync copy. Search: that shard is absent from word search; the graph still answers links and `norm`. |

## Restore, case by case

| Failure | Restore |
|---|---|
| Copy missed some entries | Catch-up from an in-sync copy’s `_repl_log`. |
| Node restarted inside the delay | Its copies report `applied_lsn` from their own disk. Catch-up. Usually seconds. |
| Node down past the delay | Replacement copy on the next ranked node: snapshot, then catch-up. |
| Volume wiped | `applied_lsn = 0`. More than `REPL_CATCHUP_BATCH` behind: snapshot, then catch-up from `L0`, even while lsn 1 is retained. A `joining` copy snapshots whenever the source is past 0. At most one batch behind, and not `joining`: replay from 1 (audit D13). |
| Copy divergent | Graph: `lost(tags, items)`, then snapshot from the reference. The tag `hole` is skipped. Shard: empty the copy and refill it from the commit set. Its other copy’s log is not the source. A shard copy that is only behind is caught up instead. |
| A shard entry every copy refuses | Parked on that shard with the reason; the set is yellow; later commits apply. Word search lacks that item until an operator acts. |
| Writer stalls past its lease | Its writes are `fenced` on every copy. Its layout stops, and its `serve` claims the workspace again on a backoff. |
| Writer dies mid-write | Next writer stores the new fence on the read set and re-reads any copy whose `applied_lsn` moved. A graph set takes the highest stable copy of a majority and propagates that tip before any new lsn. A search shard continues from a copy that can still ack; a shard copy that is only behind is caught up, and a divergent one is refilled from the commit set. A late commit is either inside that decision or aborted on `_repl:state`. |
| Write committed on fewer copies than `ack`, body can be resent | Same lsn stays occupied. Resend until `ack`. The caller does not submit a second body. |
| A copy refuses a body another copy committed | That copy is `refused`. The copies that committed are kept. Version check, then `ensure` and one resend, then refill (shard) or snapshot from a committed copy. A copy that refuses again is `failed`. The lsn stays occupied, and the call returns `Ok` once `ack` copies hold the entry. |
| Older lsn failed on every copy after a newer lsn was issued | Empty `_repl_log` row, tag `hole`, at the older lsn. Successors keep their lsns. |
| Writer dies with shard commits queued | Next writer reads each shard’s `_layout:cursor` and applies `_layout_commit` after it, in order. |
| Shard cursor behind the retained commit log | Refill from `_layout_item`. |
| One graph copy | Writes continue on 2 of 3. Reads from the others. |
| Two graph copies | Reads, the monitor, and the other workspaces continue. That wiki’s writes wait until a second copy is in sync. |
| Two graph copies wiped, the third silent at the claim | The claim waits for the third copy (the read set is not all empty). If the claim did restart at 0 with every copy empty and a copy later answers holding entries, it is `failed` as `survivor` and never rebuilt: the operator exports it first. |
| Every copy of a search set | The layout refills it from `_layout_item` on the commit set. Never from a sibling shard. |
| Every copy of a graph set | `rebuild`: re-extract from git, import model edges from the backup, replay the archive. |
| Postgres | Reads continue from the cached map. Writes stop (leases cannot renew). Flush stops too. |
| Every `venus-graph` process | No writes and no routed reads. Copies keep their data and logs. |

## Postgres tables

Surrealastic owns the `repl_*` tables and `layout_db`. Step 3’s `search_cluster` is migrated into `layout_db`. The migration runs from `crates/venus-graph`, not from the hub `schema.sql` and not from flush `jobs`.

```text
repl_lease
  name           primary key    writer:{workspace_id} | monitor
  holder         text
  fence          bigint         +1 when a different holder claims
  lease_until    timestamptz

repl_node
  node_id        primary key    "0", "1", … from repl_node_seq, never reused
  pool           graph | search
  url
  zone           text
  weight         int            default 1
  state          up | suspect | down | draining | removed
  state_at       timestamptz

repl_set
  set_id         primary key    graph:{ws} | search:{ws}:{epoch}:{shard}
  pool           graph | search
  namespace      text
  database       text
  copies         int
  ack            int
  lease          text           repl_lease.name allowed to write

repl_copy
  set_id
  node_id
  state          joining | in_sync | lagging | refused | failed
  applied_lsn    bigint         last position the writer saw (a cache; _repl:state on the copy is the truth)
  database       text null      database this copy serves; null uses repl_set.database
  primary key (set_id, node_id)

layout_db                      surrealastic
  db_id              primary key    search:{ws}
  commit_set         text           graph:{ws}
  epoch              int            +1 on a shrink or other non-doubling rebuild
  shard_count        int
  shard_count_next   int null       set while a split or rebuild is open
  replica_count      int            shard copies = 1 + replica_count
  shard_ack          int            1 for search
```

There is no role column. Every copy takes writes and reads.

Lease claim or renew, one statement:

```sql
UPDATE repl_lease
   SET fence       = fence + CASE WHEN holder = $me THEN 0 ELSE 1 END,
       holder      = $me,
       lease_until = now() + interval '10 seconds'
 WHERE name = $name AND (holder = $me OR lease_until < now())
RETURNING fence;
```

A claim that meets a copy storing a higher fence than the lease handed out (Postgres was restored from an older backup) raises its fence past the stored one in one conditional update and claims again. The raise is bounded: a stored fence more than `1 << 20` above the lease is not a restore but a corrupt or hostile copy, and the claim fails with that error and leaves the lease alone. A copy that keeps reporting a moved `applied_lsn` through the fence write is given `REPL_DOWN_MS`, then treated as unseen (audit D5). The stored fence is only a high-water mark: every holder it remembers has a lower fence, so the next write fences that holder out.

No row returned: another process holds the lease, and the writer stops. A renew that fails with an error (Postgres restarting or failing over) is retried, with a backoff up to the renew interval, and does not stop the writer. Past `lease_until` the writer refuses writes. A renew that succeeds after that, with the fence unchanged, means nobody else held the lease in between, so the writer resumes. A renew that comes back with a newer fence means another holder had the lease in between: the writer stops and gives the lease back at once. Safety does not depend on any of this: every copy checks the fence.

## Defaults

| Name | Default |
|---|---|
| Lease | 10 s, renewed every 3 s |
| `REPL_ENTRY_DOCS` / `REPL_ENTRY_BYTES` | 256 / 4 MiB |
| `REPL_LAG_MAX` | 64 entries or 1 s |
| `REPL_CATCHUP_BATCH` | 500 entries |
| `REPL_LOG_RETAIN` / `REPL_LOG_RETAIN_SECS` | 1M entries / 24 h |
| `REPL_PROBE_MS` | 1 000 |
| `REPL_DOWN_MS` | 10 000 |
| `REPL_SWEEP_MS` | 30 000, the position sweep |
| `REPL_REALLOCATE_DELAY_MS` | 60 000 (tests set it low) |
| `REPL_PLACE` | 1: layouts keep copies on their rendezvous homes. 0 for tests that place copies by hand |
| `REPL_MAX_BUILDS_PER_NODE` | 2 |
| `REPL_HEDGE_FLOOR_MS` | 20 |
| `REPL_SPECULATIVE` | `hedge` (`failover` waits for an error) |
| `SEARCH_SHARD_TIMEOUT_MS` | 2 000 |
| `SEARCH_HYDRATE_MS` | 100 |
| `SEARCH_P95_TARGET_MS` | 200 (split trigger) |
| `GRAPH_COPIES` | 1 in dev, 3 in HA; `ack` is a majority, promoted once two copies are `in_sync` ([replica sets and policy](#replica-sets-and-policy), audit D14) |
| `REPL_ARCHIVE_URL` | `file://` in dev, `s3://` in production; graph sets only |
| `REPL_BACKUP_AT` | 03:00 UTC, nightly graph export |

## Why this shape

| Practice | From | Here |
|---|---|---|
| Ordered log, append checks the previous entry | Raft log replication (index and term) | `lsn`, `prev`, `prev_fence` checked by each copy |
| Leader chosen outside the data path | Configuration master (Vertical Paxos, Kafka controller) | Postgres lease and fence. Copies never vote. |
| Fencing token checked by the store | Leases with a monotonic token | `fence` in every guarded write |
| Majority ack, majority read at takeover | Quorum replication | Graph sets: ack 2 of 3; takeover reads 2 |
| Base backup plus log replay | PostgreSQL | Snapshot at `L0`, replay after it |
| Rendezvous placement | HRW hashing | Exact homes for any N, minimal movement |
| Delayed reallocation | Elasticsearch `node_left.delayed_timeout` | 60 s before a replacement copy |
| Hedged requests | Tail-latency practice | One hedge per set after p95 |

Not taken: Raft between SurrealDB processes (the layer is the only writer; Postgres chooses it), gossip (membership is a few rows with `NOTIFY`), read repair and hinted handoff (one fenced writer per set, catch-up from the log), a fork of the SurrealDB server.

## Compared with Elasticsearch

Moved to [semantic graph README — Compared with Elasticsearch](./README.md#compared-with-elasticsearch).

## Do not

- Let a SurrealDB copy open a connection to another copy.
- Write a replicated database outside surrealastic.
- Send a write without `lsn`, `prev`, and `fence`, or accept one that fails the guard.
- Send live entries to a `lagging` copy, or more than one entry in flight to a copy.
- Use a string id or a field scan for `_repl_log` or `_layout_item`.
- Write DDL to a copy outside `ensure` or a guarded entry.
- Fill a shard by replaying the commit log from the start, or refill into a database that still has rows.
- Overwrite an item row whose `item` differs from the write.
- Keep the shard cursor anywhere but in that shard’s own database.
- Reuse a `node_id`.
- Use `rand::*`, `time::now()`, id-less `CREATE`, or increments in a replicated body.
- Choose a lagging copy as the takeover reference while a quorum answers.
- Give the caller a new lsn while a body that committed on fewer copies than `ack` is still on a copy.
- Roll the head back over an lsn that was sent to a copy unless every copy rejected the body: a transport miss is an unknown outcome, and the same body is resent.
- Count a `joining` copy, or an empty copy while another copy is not empty, toward a takeover majority.
- Mark a copy `in_sync` when a catch-up returned at head 0 and no fill gave it rows, or count such a copy toward `ack` or as another write target.
- Conclude that a set restarted while a live member's state read only timed out.
- Start a SurrealDB node without `--strict`.
- Start `serve` on a deployment whose first graph node is not yet joined, unless the dev shape is the intended map.
- Rebuild a copy that holds acked entries the new majority lacks (`survivor`).
- Hold a wiki’s reads, probes, or other workspaces behind one set’s quorum wait: gate that set’s writes.
- Write copy state or membership, or drop a database, from a layout whose writer lost the lease.
- Remove a copy from a `draining` node when no successor can keep the set at `copies`.
- Raise a lease fence on a copy’s word without bound.
- Retry a shard entry every copy refuses in a loop: park it.
- Send maintenance reads on the connection that carries live entries.
- Leave an lsn with no `_repl_log` row between a copy’s `applied_lsn` and the head.
- Append a data entry during takeover before the new fence is stored on the copies the reference was chosen from.
- Read from a `joining`, `lagging`, `refused`, or `failed` copy.
- Restore a copy that committed a body to `prev` because another copy refused it. Repair the copy that refused.
- Resend a refused body in a loop. A refused copy gets one resend after `ensure`, then a rebuild.
- Place two copies of one set in one zone.
- Use `hash % N` for documents or copies.
- Move copies when a node is `down` for less than the delay.
- Rebuild a search shard from another shard, or catch a divergent shard copy up from its other copy’s `_repl_log`.
- Refill a shard copy that is only behind its other copy.
- Rebuild a graph from markdown while a graph copy or backup exists.
- Return a per-shard failure from `layout.write`. The caller hears only that the commit set did not ack.
- Put Postgres on the per-write or per-read path.
- Flip `shard_count` before every new set has an in-sync copy at its head.
- Block `last_flushed` on a graph or search write.

Invariant: every search row’s `indexed_sha` equals the graph `indexed_sha` it was copied from; Venus puts the page’s `indexed_sha` in each item body. The projection clock is that shard’s `_layout:cursor.commit`. `page.search_sha` and `page.search_error` stay on the graph schema; the owner does not stamp them from a shard ack and does not retry from `search_error`. A copy’s `applied_lsn` ≤ its set’s head. Two copies with the same `(applied_lsn, applied_fence)` have the same data. A pack may say that word search lags, the same way AB2 says the index lags the live page.

Gist updates project again after the semantic pass (heading gist field only), as a new search entry. Model edges stay on the graph. The semantic call does not read the search store.

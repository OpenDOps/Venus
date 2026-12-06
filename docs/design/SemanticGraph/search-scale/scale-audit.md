# Search cluster audit: design, code, and security

This audit is the merged record of three passes over the whole search cluster: the design in [scale.md](../scale.md) and its subplans ([plan.md](./plan.md) steps 1–13, [recover.md](./recover.md), [divergence.md](./divergence.md)), and every source file of [surrealastic](../../../../crates/surrealastic/src) and [venus-graph](../../../../crates/venus-graph/src). The first pass (2026-12-04) read the system as one whole for limits that show up only at scale, per-file performance problems, and invalid, oversized, or wrongly marshalled inputs. The second pass (2026-12-04, `design-code-review`) and the third (2026-12-05, `design-code-review-v2`, run blind without reading the other two) reviewed scale.md against the code with three role passes each. Their findings are merged here: identical findings are one issue, every step, fix, and test of each pass is kept, and the four decisions already taken keep their status. The three runs stay on record as [scale-audit-pass1](./scale-audit-pass1.md) (the first pass, as this file stood before the merge), [scale-audit-skilled](./scale-audit-skilled.md), and [scale-audit-v2](./scale-audit-v2.md). The mapping from their ids to this file's is in [Merged issue index](#merged-issue-index).

**Scope.** Steps 1–13 are shipped. Step 14 (archive, nightly export, point-in-time restore, `rebuild` from backup) and step 15 (split, epoch rebuild, trigger) are not started and are not reviewed as bugs; where live code has a seam for them (`shard_count_next` dual apply, `trim_graph`, `flip_epoch`, `REPL_ARCHIVE_URL`) only what runs today is judged. `serve` consuming `graph_jobs` rows without reading markdown is by design (the extraction board is next).

**Method.** Static read in the first two passes; the third ran 18 edge-case experiments written as scratch tests against the `graph` profile and removed afterwards (the three source files that carried in-module scratch tests were restored to their recorded byte sizes and the working-tree diff hash re-checked). The repo's own live suites were **not** re-run in any pass. Findings already tracked in [steps-1-9-issues](./steps-1-9-issues.md), [recover-spec-review](./recover-spec-review.md), [monitor-issues](./monitor-issues.md), [third-node-issues](./third-node-issues.md), and [graph-copies-review](./graph-copies-review.md) are linked, not repeated. Rechecked and found clean: the guarded script, its bound parameters, its check order and transaction; lane ordering and one entry in flight per copy; the occupied-lsn and hole paths for genuine rejections; the refused ladder for live writes; takeover's read set, fence storage, reference election, and fence-first ordering; the snapshot slot, `L0`, import, and lease-fenced switch; catch-up fence handling, prefix checks, and one job per lane; refill paging by key; retention floors, pins, and arithmetic; `_layout_rids` shrink semantics; build slot ordering; placement rules, scoring, zone rule, and id reuse; the monitor state transitions and lease guard; router eligibility, candidate choice, hedge, failover, and RAII; the position sweep; lease claim, renew rules, and the one-statement claim; parameterised Postgres (every data value in [store.rs](../../../../crates/surrealastic/src/store.rs) is a bound parameter); `switch_copy_databases`; rendezvous scoring; `accept_sql`'s five refusals; Venus input validation (`doc_id`, `literal()`, `accepted_rid`); `Body::append` parameter renaming; `Unsettle::drop`; the lock discipline in `Writer::write`'s issue path; the record bounds in `journal.rs`; `fault` feature gating; no secrets in error text.

**Code map.**

| File | Owns |
| --- | --- |
| [writer.rs](../../../../crates/surrealastic/src/writer.rs) | `Writer::write` (lsn issue, ack, occupied, hole, settle), `load_set` (claim and takeover), `Mover` (repairs, `rebuild`, `refill_shard`, `retain`, `verify_rows`), `LaneCopy` (lane `send`, `catch_up`, `snapshot`), renew loop, pins, `report_lost`, `fences_through` |
| [layout.rs](../../../../crates/surrealastic/src/layout.rs) | `Layout::open/write/read/lag`, `commit_chunks`, `push_item/push_manifest`, `fan_out`, pump and apply queue, probe loop, refill (`build_copy`, `switch_built`), placement, node watch, `ItemPages`, `entries_from_log`, `node_ready` |
| [cluster.rs](../../../../crates/surrealastic/src/cluster.rs) | `Cluster::connect/claim/ensure`, build slots (`repl_build`), per-copy build locks, `maint_raw/maint_json` (400 ms), map watch, node and set upserts |
| [router.rs](../../../../crates/surrealastic/src/router.rs) | `read_set` (pick, hedge, failover, eject), `read_layout`, map reload, `fail_kind` |
| [link.rs](../../../../crates/surrealastic/src/link.rs) | one `Conn` per node with a `gate` mutex, `SendError` classification, `dial`, `apply`, `parse_reply`, `query_json`, `log_fences`, `repl_state_row` |
| [store.rs](../../../../crates/surrealastic/src/store.rs) | DDL, leases, build slots, node and copy state writes, `switch_copy_databases`, `layout_db` |
| [http.rs](../../../../crates/surrealastic/src/http.rs) | HTTP/1.0 `/export` `/import` `/version`, temp dump file, `import_failed` |
| [body.rs](../../../../crates/surrealastic/src/body.rs), [guard.rs](../../../../crates/surrealastic/src/guard.rs) | `Body` builder, `accept_sql`, `split_bytes`; `Entry`, the guarded script, `classify` |
| [monitor.rs](../../../../crates/surrealastic/src/monitor.rs), [place.rs](../../../../crates/surrealastic/src/place.rs), [config.rs](../../../../crates/surrealastic/src/config.rs) | monitor lease and probes, rendezvous `homes`, every knob |
| [project.rs](../../../../crates/venus-graph/src/project.rs), [jobs.rs](../../../../crates/venus-graph/src/jobs.rs), [allocation.rs](../../../../crates/venus-graph/src/allocation.rs), [query.rs](../../../../crates/venus-graph/src/query.rs), [main.rs](../../../../crates/venus-graph/src/main.rs) | Venus: `project`, `GraphOwner`, `serve`, `claim_job/run_job`, seeding, `@@` and `exact`, the 1 s claim loop |

Code is referenced by function name, because line numbers move. **Live** issues happen in the dev shape today. **Latent** issues name the precondition they need.

**Progress (2026-12-05).** Open: C1–C2, H1–H15, M1–M21, L1–L15. Decisions taken: D1–D4. Open decisions: D5–D9. Verification experiments: 15 confirmed, 1 disproved, 2 blocked.

## Domain context profile

| Dimension | Derived from doc & code |
| --- | --- |
| **System archetype** | A library (`surrealastic`) embedded in the `venus-graph` process that turns stock SurrealDB servers into a fenced, log-replicated, rendezvous-placed cluster, with Postgres as an off-data-path control plane. Four in-process roles: Writer (lease `writer:{ws}`, lsn issue, per-copy lanes, catch-up, snapshot, repairs, retention, placement), Layout (commit set plus shard sets, apply queue, pump, refill, probe loop, node watch), Router (read path), Monitor (lease `monitor`, node state). Venus is the owner: bodies, items, `Owner` hooks. |
| **Unit of work & scarce resources** | One job → `Layout::write` → one commit-set entry plus one entry per shard (each ≤ 256 items / 4 MiB; every item body is stored three times on a graph copy: `_repl_log.body`, `_layout_commit.items`, `_layout_item.body`). One read → per-shard query (hedge or failover) plus one hydrate read. Scarce: RocksDB disk (1 GB container cap, 64 MB block cache), process memory, one WebSocket per node per process, Postgres pool, 2 build slots per node, the two leases. Grows: graph `_repl_log` (untrimmed in `serve` until step 14, by design), `_layout_commit`, the in-memory shard queue, the SDK's 64 MiB inbound WebSocket message cap (a hard limit the design never names). |
| **Trust boundaries & actors** | Venus → `Layout::write` / `Writer::write` (`Item`, `Body`; `rids` unvalidated in the crate); operator env → `Config::from_env` (zero and garbage accepted); Postgres map rows (`repl_node.url`, `repl_set.namespace/database/copies/ack`, `layout_db.shard_count`, no CHECK constraints); SurrealDB replies and error text, classified by substring (`guard::classify`, `link::{transient_message, resource_message}`, `router::fail_kind`, `monitor::probe_node`) and parsed by a custom display parser; HTTP export/import on a hand-written client; the sidecar's `graph_jobs` rows; user `@@` text interpolated into a string literal. |
| **Dev-vs-production delta** | Loopback `IP:port` URLs and node ids `0,1,2,4,5` seeded on every `serve`; zone = node id; plaintext in dev vs `wss://` in production; one workspace; everything on one host hides the shared-connection and request-latency costs; `docker pause` stands for a black-holed peer; Postgres clock for `lease_until` and `state_at`, local clock for the lease check. |
| **Stateful entities & knobs** | `repl_copy.state` (joining, in_sync, lagging, refused, failed with a reason), `repl_node.state` (up, suspect, down, draining, removed), per-shard `Pending` queue, `_layout:cursor`, snapshot stages, build slots, leases with `raise_fence`, `graph_jobs`, router map and 5 s ejections, retention pins. Knobs: lease 10 s / renew 3 s, `REPL_ENTRY_DOCS` 256, `REPL_ENTRY_BYTES` 4 MiB, `REPL_LAG_MAX` 64 / 1 s, `REPL_CATCHUP_BATCH` 500, `REPL_LOG_RETAIN` 1M / 24 h, `REPL_LOG_ALERT` 5M, `REPL_VERIFY_MS` 30 s, `REPL_PROBE_MS` 1 s, `REPL_DOWN_MS` 10 s, `REPL_SWEEP_MS` 30 s, `REPL_REALLOCATE_DELAY_MS` 60 s, `REPL_MAX_BUILDS_PER_NODE` 2, `SEARCH_SHARD_TIMEOUT_MS` 2 s, `SEARCH_HYDRATE_MS` 100, `GRAPH_COPIES` 1 or 3; code constants `PROBE_DIAL` 400 ms, `SOURCE_WAIT` 8 s, `IO_TIMEOUT` 120 s per read. |

---

## Decisions

Decisions to make before implementing the fixes that depend on them. D1–D4 were taken on 2026-12-04, each the recommended option, and keep that status; their fixes below follow those choices. The open decisions list the recommended option first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) | What happens to a tip lsn whose outcome is unknown after transport errors? | **Taken:** keep it occupied and resend the same body until ack. Closed: convert it to a `hole`; roll the head back and reissue the lsn | [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there) | Taken |
| [D2](#d2-who-checks-a-body-read-back-from-a-peer) | Who checks a body read back from a peer's `_repl_log` before it is replayed? | **Taken:** the writer. Reserved tables are off limits, and a digest of the log row is compared at replay. Closed: the guard alone | [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist), [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) | Taken |
| [D3](#d3-is-a-job-larger-than-one-entry-one-unit) | Is a job larger than one entry one unit, or may its committed chunks stand alone? | **Taken:** fan out each chunk as it commits, and split at document boundaries. Closed: whole-job fan-out | [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | Taken |
| [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) | How much maintenance traffic shares the socket that carries live entries? | **Taken:** a per-node pool, and maintenance reads on their own sockets. Closed: one socket per (node, database) | [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads), [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) | Taken |
| [D5](#d5-what-bounds-a-peer-supplied-fence) | What bounds a fence a copy reports to a claim? | Refuse to raise the lease fence past `current + 1 << 20` and fail the claim (recommended) · Raise without bound and rely on the operator (today) | [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | Open |
| [D6](#d6-when-a-shard-body-is-refused-by-every-copy) | When every copy of a shard refuses the same body, skip it or hold the shard? | Park the commit in a dead-letter list, mark the shard yellow with the reason, keep applying later commits (recommended) · Hold the shard's queue and retry with backoff | [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | Open |
| [D7](#d7-store-each-item-body-once-on-the-commit-set) | Store each item body once on the commit set? | Keep `_layout_commit.items` without the body and read it from the commit's `_repl_log` row (recommended) · Keep the body in both tables (today) | [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | Open |
| [D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) | When a graph majority reads empty at a claim and the one copy that still holds history is silent, keep it or let the divergent-copy rule rebuild it from the empty reference? | Quarantine the survivor for the operator (recommended) · Keep today's behaviour and document it | [C2](#c2-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference-and-destroyed) | Open |
| [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) | Trim `_layout_commit` on a graph commit set before step 14 archives `_repl_log`? | Trim by its own floor now (recommended) · Keep both until step 14 and fix the doc | [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | Open |

### D1. What happens to a tip lsn whose outcome is unknown

**In one sentence.** A write whose copies answered with transport errors is "unknown", not "nobody committed": the lsn stays occupied and the same body is resent until `ack` copies hold it, instead of moving the head back and letting the next job reuse the lsn under a different body.

**Surrounding context & data flow.** The design's "when a write does not reach ack" section already says "the body can still land … That lsn stays the head and stays occupied by that body. The writer resends the same entry." `Writer::write` applies that rule only when at least one reply confirmed a commit. When every reply is a transport miss and the lsn is still the tip, it calls `rollback_head` and returns `Err`. But `LaneCopy::send` times out at 8 s while the detached apply task keeps running and can commit afterwards; the copy then holds a body at an lsn the writer has given back. The guard's `already` branch compares `(lsn, fence)` only, so a reissued body at the same lsn is silently dropped on that copy. The takeover checks (`same_log_prefix`, `tail_of`) compare fences, not bodies, so they never see it.

```mermaid
sequenceDiagram
    participant W as Writer
    participant X as Copy X
    participant Y as Copy Y (busy gate)
    W->>X: entry N, body B1
    W->>Y: entry N, body B1
    Y-->>W: timeout at 8 s (apply task still running)
    X-->>W: connection reset
    Note over W: committed = [], is_tip → rollback_head → N-1, Err
    Y->>Y: apply task takes the gate later, commits B1 at (N, F)
    Note over W: job re-run with body B2 → issues N again (prev N-1, fence F)
    W->>Y: entry N, body B2
    Y-->>W: already (lsn N, fence F match) — B2 dropped
    W->>X: entry N, body B2
    X-->>W: ok
    Note over W,X: Ok(N) returned; X holds B2, Y holds B1 at the same (N, F)
```

**How the decision changes it.** The head never moves back over a sent lsn. The diagram ends after the timeout with the lsn occupied. `settle_short` resends B1 until `ack` copies hold it, and the re-run job receives lsn N+1.

**Taken (2026-12-04).** Keep the lsn occupied and resend the same body until ack. A transport miss on a sent lane is an unknown outcome, not a rollback. `settle_short` already does this for the short-of-ack case, so no new state is added. The caller waits, then gets `Ok`. Closed: converting the lsn to a `hole`, and rolling the head back.

**Impact.** Safety: removes a silent divergence that no later check detects. Availability: a write with an unknown outcome holds the set's gate for the length of the resend loop instead of returning an error at once. D2's digest is the second line for the copies that already hold the first body.

---

### D2. Who checks a body read back from a peer

**In one sentence.** A body read from a copy's `_repl_log`, or from an export, is data from a peer until the writer has checked it: the replication tables are off limits to it, and the log row carries a digest the guard compares when a body is replayed or resent.

**Surrounding context & data flow.** Catch-up reads `_repl_log` rows from a source copy and rebuilds each body with `Body::from_logged`, which applies no builder checks; the only gate before `link::apply` is `accept_sql`, a denylist of four patterns. The body is spliced into the guarded script before `UPDATE _repl:state`, so a body of `DELETE _repl:state` makes the trailing update match nothing: the copy reports position 0, the next entry answers `gap at 0`, and catch-up restarts from 1 onto the same row. A snapshot export is root-executed SurrealQL from the source node, posted by `http::import` with the root credentials.

**Taken (2026-12-04).** The writer checks a body read back from a peer before it is replayed. Reserved tables (`_repl`, `_repl_log`, `_layout*`) may not appear in a replayed statement. The `define()` head rule applies to logged DDL. `_repl_log` stores a digest of its body, and the guard's `already` branch compares it. Closed: leaving the check to the guard alone.

**Impact.** One digest per log row (about 32 bytes). A stricter replay gate can refuse an entry an older release wrote, and that copy goes to `refused` rather than skipping the entry.

---

### D3. Is a job larger than one entry one unit

**In one sentence.** Each commit chunk is fanned out to the shards as soon as it acks, and chunks are cut at document boundaries, so a failure on a later chunk leaves the shards behind, never missing.

**Surrounding context & data flow.** `project` builds one body for a job; `commit_chunks` may emit several entries (over `REPL_ENTRY_DOCS` items or `REPL_ENTRY_BYTES`); `Body::split_bytes` cuts at statement boundaries, which can fall between one document's `DELETE page` and its `UPSERT`. `Layout::write` commits every chunk first and calls `fan_out` once with all items at the end. A failure on chunk k returns `Err` before any shard hears of chunks 1..k−1; the next successful write moves each shard's cursor past those commits, and `rebuild_queue` at takeover starts after the cursor.

```mermaid
flowchart LR
    P["project: 300 docs"] --> C1["chunk 1 (lsn 10): acks"] --> C2["chunk 2 (lsn 11): fails"]
    C1 -.->|"today: no fan_out until all chunks"| G["_layout_commit:10 on the graph; shards never receive it"]
    C2 --> E["Err → job pending/failed; next write's fan_out moves cursors past 10"]
    C1 ==>|"taken: fan out per chunk"| S["shards apply lsn 10's items (search behind, not missing)"]
```

**Taken (2026-12-04).** Fan out each chunk as soon as it commits, and cut chunks at document boundaries. Pre-validate the whole job (key collision, document ids) before the first chunk. Search may sit one chunk behind the graph, which the design already allows. Closed: holding fan-out until every chunk of the job has committed.

**Impact.** `Layout::write` changes shape: the chunk loop and the fan-out interleave. `lag()` is truthful during a multi-chunk job, not only after it.

---

### D4. How much maintenance traffic shares the live socket

**In one sentence.** The socket that carries live entries carries only small guarded writes; catch-up reads, refill page reads, `_layout_commit` pages, retention, the row verify, and router reads move to maintenance sockets, and the lane's timeout starts when the query is sent, not when the job is dequeued.

**Surrounding context & data flow.** `Cluster::conns` holds one `Conn` per node per process, and every query function holds `conn.gate` across its await because each script starts with `USE NS … DB …`, which is per-connection session state. All of a process's writers and the router share that `Cluster`. A refill's page writes for wiki A, a catch-up read for wiki B, and a `Layout::open` page read all queue on the same gate as wiki C's live entry and its `@@` read. The lane's 8 s timeout counts the gate wait; a router read timeout calls `drop_node`, which disconnects the socket the writer lanes use.

**Taken (2026-12-04).** A per-node pool of a few sockets, and a strict split. Live entries stay alone on the gated socket. Catch-up reads, refill page reads, `_layout_commit` pages, retention, the row verify, and router reads use maintenance sockets. The lane's timeout starts when the query is sent, not when the job is dequeued. The per-node throughput bound is stated in scale.md. Closed: one socket per (node, database).

**Impact.** One more dial per node for the maintenance socket, which `maint_conns` already dials. The router no longer drops a writer's socket on a read timeout. An entry no longer times out before it is sent, which removes that trigger of C1.

---

### D5. What bounds a peer-supplied fence

**In one sentence.** A claim that meets a stored fence above its own raises the lease fence only up to a bounded distance; a copy that reports a fence near `i64::MAX` fails the claim instead of bricking the lease.

**Surrounding context & data flow.** `fence_read_set` reads `_repl:state.fence` from each copy; a value above the claim's fence becomes `StoredFence`, and `Cluster::claim_with` → `fence_past` → `store::raise_fence` sets the lease fence to `GREATEST(fence, stored) + 1` with no ceiling. The fence is monotonic. One corrupted or malicious copy in the read set can push the lease to `i64::MAX − 1`; the next holder change then overflows `fence + 1` in `claim_lease` and every later claim errors until an operator edits Postgres. The same loop re-reads a copy that reports a moved `applied_lsn` with no sleep and no iteration bound, so a copy that never settles holds `Layout::open` forever.

**Options.**

- **Raise only past a bounded distance (`current + 1 << 20`) and fail the claim with an error otherwise; bound `Moved` per copy by `REPL_DOWN_MS`, then treat the copy as unseen (recommended).** A genuine Postgres restore from an old backup (recover review L8) still passes; a hostile number needs an operator.
- **Raise without bound (today).** Simple, and one bad copy can make the wiki's lease unclaimable.

**Impact.** None in normal operation; a clear error path for a corrupt copy.

---

### D6. When a shard body is refused by every copy

**In one sentence.** A shard entry that both copies refuse is parked with its reason and the shard keeps applying later commits, instead of being re-sent every 200 ms forever behind the shard's whole queue.

**Surrounding context & data flow.** `Writer::write` returns `Err` when every copy rejects a body and the lsn is the tip (the design's "every copy refusing the same body … the caller receives the error"). For a shard set the caller is the layout's pump, not Venus: `apply_group` returns `Err`, the commit stays queued, and the 200 ms pump re-sends it indefinitely; later commits queue behind it; `lag()` grows; `min_commit` reads answer `behind`. After the age limit the shard is refilled from `_layout_item`, and the refill writes the same body through `run_body` and fails the same way.

**Options.**

- **Park the commit in a dead-letter list per shard, mark the set yellow with the reason, keep applying later commits (recommended).** Word search lacks that item until an operator acts, and the condition is visible.
- **Hold the queue and retry with backoff.** "Search is behind or equal" holds for the item, but the whole shard is behind for as long as the body is refused, and nothing surfaces it.

**Impact.** One new per-shard list and one reason column value; the refill skips a parked item.

---

### D7. Store each item body once on the commit set?

**In one sentence.** Until step 14, `_layout_commit.items` on a graph commit set keeps `(key, item, tag, rids, delete)` without the body, and a refill or replay reads each key's body from the commit's `_repl_log` row, instead of storing every item body in both tables.

**Surrounding context & data flow.** `push_item` binds the body into the `_layout_item` upsert and `push_manifest` binds it again into the `_layout_commit` row; both statements are the commit entry, so `_repl_log` carries the body a third time ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)). The log already holds every version of every body. A refill (`ItemPages::next`) or a replay that needs the body of key K at commit C reads `_repl_log:C`: one read per commit, paged.

**Options.**

- **Keep `_layout_commit.items` without the body and read the body from the commit's `_repl_log` row (recommended).** The log already holds every version. Removes one of the four copies on disk and one in the log (25 %). Costs one read per commit on refill.
- **Keep the body in both tables (today).** One less read on refill, 25 % more disk and a larger log.
- **Make `_layout_item` a projection of `_layout_commit`** (a later design change, if the per-commit read is too slow): drops the `_layout_item` upsert's copy from the log.

**Impact.** Refill latency on a shard behind the oldest retained commit; nothing on the write path. Open only if [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)'s fix 3 is not accepted as written.

---

### D8. Keep or rebuild a silent survivor of a wiped majority

**In one sentence.** When two of three graph copies read empty at a claim, the third copy that still holds the acked history but did not answer must be left untouched (`failed`, logged, never snapshotted over) until an operator decides, instead of being rebuilt from the empty reference and destroyed the moment it answers `divergent`.

**Surrounding context & data flow.** scale.md's takeover rule is correct for the copy it was written for: a copy holding an entry the majority never acked is divergent and is rebuilt from the reference, with `lost(tags)` re-running its jobs. `load_set` applies that rule through `restarted` → `owner.rebuild`, then the first live write: the survivor replies `divergent`, `Mover::note_out` → `fail_at` → `rebuild` snapshots the empty reference over it and removes its database, and `report_lost` hands every tag to `lost`. The quorum is honoured, but the entries the survivor holds were acked when the other two copies were alive (scale.md: "A graph write that was acknowledged survives the loss of any one copy"); losing two copies is outside that promise, yet the data is still there and the layer is the thing that deletes it. Model edges are not in git and step 14 has no backup yet, so the loss is irreversible. The design's restore table covers "every copy" and "one copy", not "a majority wiped, one silent".

```mermaid
sequenceDiagram
    participant W as new writer (claim)
    participant A as copy A (wiped)
    participant B as copy B (wiped)
    participant C as copy C (survivor, paused)
    Note over W,B: Today: read set A, B read empty
    W->>A: _repl:state
    A-->>W: none
    W->>B: _repl:state
    B-->>W: none
    Note over W: restarted, head 0, epoch flip
    C->>C: resumes
    W->>C: entry 1, prev 0
    C-->>W: divergent (holds 1..=1000)
    W->>C: snapshot from A at L0 0, lost(all tags), remove old database
    Note over W,C: Recommended: when restarted and C.applied_lsn > 0
    Note over W,C: mark C failed (survivor), never rebuild, log for the operator
```

**Options.**

- **Quarantine the survivor (recommended).** When `restarted` is set for a commit set, any configured copy outside the read set whose Postgres `applied_lsn` is above 0 is marked `failed` with a new reason (`survivor`) the moment it answers, is never a write target, catch-up source, or rebuild target, and the writer logs one line telling the operator how to export it. The set runs on the empty majority as today. Costs: one more `FailReason` and a branch in `note_out`; the operator must act (export, then `remove_node` or a manual clear) before that copy is recycled.
- **Keep today's behaviour and document it.** Zero code; scale.md gains a row ("a majority wiped, the last copy silent: its history is discarded, every job re-run from git, model edges lost until step 14"). Leaves the irreversible loss in place for the one scenario where the data still exists.

**Impact.** Safety over automatic recovery for a rare double fault; no change to the quorum rule, the fence rule, or the live write path. Step 14's backups make the quarantine less critical but do not remove the case (a restore point older than the lost edges). Unchanged: Divergent copy handling in every other case ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) is about recognising the reply, not what to do with it).

---

### D9. Trim the commit queue on graph sets before step 14

**In one sentence.** `_layout_commit` on a graph commit set should be trimmed by its own floor (the lowest shard cursor, bounded by `REPL_LOG_RETAIN` / `REPL_LOG_RETAIN_SECS`) now, while `_repl_log` keeps waiting for step 14's archive, instead of both growing without bound.

**Surrounding context & data flow.** scale.md (Log retention) gives `_layout_commit` "its own floor … bounded by the same limits", and recover.md step 9 says `serve` "does not trim graph commit sets". `Mover::retain` implements the second sentence for both tables: `if set.commit && set.row.pool == "graph" && !trim_graph { return Ok(()) }` runs before the `commit_through` computation, so neither table is ever trimmed on the fixture wiki. Each commit stores its whole item list in `_layout_commit:{lsn}`; the graph `_repl_log` stores the same bodies again. `REPL_LOG_ALERT` counts only `_repl_log`.

```mermaid
flowchart LR
    J[graph_jobs job] --> C[commit entry on the graph set]
    C --> L[_repl_log lsn: body + _layout_item upserts]
    C --> Q[_layout_commit lsn: every item body]
    C --> I[_layout_item key: current body]
    L -.->|waits for step 14 archive| X[(kept)]
    Q -.->|today: also kept forever| X
    Q -.->|recommended: floor = lowest shard cursor, limits| D[(DELETE range)]
```

**Options.**

- **Trim `_layout_commit` by its floor now (recommended).** Split the early return: run the `commit_through` / `layout_commit_through` computation and the `DELETE _layout_commit:..=` for graph sets, keep `_repl_log` whole until step 14. Safe because a shard behind the oldest `_layout_commit` is refilled from `_layout_item` by design, and a point-in-time restore replays `_repl_log`, not the queue. Also count `_layout_commit` in `alert_log_size`. Cost: a few lines in `retain` and a recover.md line.
- **Keep both until step 14 and fix the doc.** Say in scale.md that `_layout_commit` on a graph set is unbounded until the archive lands. Costs disk on a 1 GB cap and leaves `REPL_LOG_ALERT` undercounting.

**Impact.** Halves the unbounded growth of every graph volume in `serve`; no operator-visible change otherwise. Unchanged: the `_repl_log` floor, pins, and the step-14 archive seam.

---

## Issues

Ordered by severity. Role: the pass that found it (`Architect`, `Security`, `Performance`, `Cross-role`), or the kind of defect. The last line of each issue names the earlier file and id it comes from, or the ones it merges.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there) | Critical | A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there | Architect / Correctness | Live (lost reply + other targets failing) | D1 taken, D2 taken | Open |
| [C2](#c2-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference-and-destroyed) | Critical | A silent survivor of a wiped graph majority is rebuilt from an empty reference and destroyed | Architect / Data loss | Latent (two graph copies wiped while the third is silent at the claim) | D8 | Open |
| [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) | High | Engine, I/O, and statement errors are classified by substring: engine errors count as body rejections and link words eject nodes | Security / Classification | Live (E1, E9); Latent (hole on overlapping writes) | — | Open |
| [H2](#h2-one-oversized-document-wedges-a-wikis-writes) | High | One oversized document wedges a wiki's writes | Robustness | Live | — | Open |
| [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) | High | A malformed stored body is replayed as empty, skipped, or fails every refill, depending on the table | Security / Unmarshalling | Latent (corrupt or Display-mangled row) | D2 taken | Open |
| [H4](#h4-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies) | High | `verify_rows` splices table names a peer returns into SQL sent to other copies | Security / Injection | Latent (compromised or buggy copy) | — | Open |
| [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist) | High | A body read from a peer is replayed under the writer's fence with only the denylist | Security / Poisoning | Latent (compromised source copy) | D2 taken | Open |
| [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | High | A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever | Security / Validation | Latent (corrupt or hostile copy) | D5 | Open |
| [H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal) | High | The health probe rejects hostnames and TLS URLs and needs an IP literal | Cross-role / Deployment | Latent (blocks TLS and multi-host) | — | Open |
| [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | High | A job larger than one entry strands its committed chunks off every shard | Architect / Correctness | Live (multi-chunk job, later chunk fails) | D3 taken | Open |
| [H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor) | High | `serve` never reclaims a writer lease and opens layouts before the router and monitor | Architect / Availability | Live | — | Open |
| [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads) | High | One gated socket per node serialises every wiki's writes and reads | Performance / Concurrency | Live | D4 taken | Open |
| [H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands) | High | Retention scans and trims under a 400 ms cap inline on the write path, so a trim of more than a few thousand rows never lands | Cross-role / Scale | Live (a trim range past a few thousand entries) | — | Open |
| [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths) | High | Whole-log reads on the claim and rebuild paths | Cross-role / Scale | Latent (graph log past ~64 MiB) | — | Open |
| [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) | High | Catch-up reads a whole batch of bodies by count through the live socket, and a slice over 64 MiB resets the connection | Security / Scale | Live (gate hold); Latent (slice over 64 MiB) | D4 taken | Open |
| [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | High | The graph set stores every item body four times per commit, and neither `_repl_log` nor `_layout_commit` is ever trimmed | Architect / Scale | Live | D7, D9 | Open |
| [H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item) | High | Commit chunking is quadratic in items and statements: past 256 items about 16 ms per item | Performance / CPU | Live (seconds on a few hundred real documents) | — | Open |
| [M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics) | Medium | Degenerate map rows: `ack = 0` acks a write with nothing committed, `shard_count = 0` panics | Security / Validation | Latent (operator SQL, restored backup) | — | Open |
| [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards) | Medium | Operator strings reach SurrealQL as identifiers and HTTP as headers, and `LIKE` patterns as wildcards | Security / hardening | Latent (non-dev) | — | Open |
| [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns) | Medium | The body rule is a denylist of four patterns | Security / hardening | Latent | — | Open |
| [M4](#m4-rids-are-deleted-with-no-table-allowlist) | Medium | `rids` are deleted with no table allowlist | Security / poisoning | Live (needs a wrong `rids`) | — | Open |
| [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) | Medium | Guard replies are recognised by substring in arbitrary server text | Security / Classification | Live, rare (E3) | — | Open |
| [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever) | Medium | Bad inputs panic instead of failing the job, and a repeating job error is retried every second forever | Cross-role / Robustness | Live (the retry); Latent (the panic, E13) | — | Open |
| [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | Medium | A shard entry every copy refuses blocks that shard's queue forever | Architect / Dead state | Latent (schema-refused shard body) | D6 | Open |
| [M8](#m8-repairs-have-no-retry-and-refused_again-is-never-repaired-or-replaced) | Medium | Repairs have no retry, and `refused_again` is never repaired or replaced | Architect / Dead state | Live (transient repair failure); Latent (second refusal) | — | Open |
| [M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder) | Medium | A catch-up refusal never enters the refused repair ladder | Architect / Dead state | Latent (schema drift while a copy was down) | — | Open |
| [M10](#m10-rebuild_queue-errors-fail-layoutopen-so-a-slow-search-copy-takes-the-graphs-writer-down) | Medium | `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down | Architect / Availability | Latent (commit copy over 400 ms at open) | — | Open |
| [M11](#m11-copy-state-writes-are-not-lease-guarded-and-a-fenced-layout-keeps-writing) | Medium | Copy-state writes are not lease-guarded and a fenced layout keeps writing | Cross-role / Authority | Live (window after a lease moves; E14) | — | Open |
| [M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies) | Medium | A `graph_jobs` row is stranded when its claimant dies | Architect / Dead state | Live (E7) | — | Open |
| [M13](#m13-the-shard-backlog-is-unbounded-in-memory-loaded-whole-at-takeover-and-drained-inline-on-the-write-path) | Medium | The shard backlog is unbounded in memory, loaded whole at takeover, and drained inline on the write path | Performance / Memory | Live after a shard outage; Latent (long outage, large backlog) | — | Open |
| [M14](#m14-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send) | Medium | The guarded-write reply echoes every row, and every entry is validated, serialised, and echoed several times per send | Performance | Live | — | Open |
| [M15](#m15-the-position-sweep-fires-notify-repl_map-for-every-moved-copy-every-process-reloads-the-whole-map) | Medium | The position sweep fires `NOTIFY repl_map` for every moved copy; every process reloads the whole map | Performance | Live | — | Open |
| [M16](#m16-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over) | Medium | Reads after a database switch fail as statement errors instead of failing over | Architect / Availability | Latent (map-reload window) | — | Open |
| [M17](#m17-every-write-costs-every-shard-a-transaction-cursor-only-for-shards-without-items) | Medium | Every write costs every shard a transaction, cursor-only for shards without items | Performance / Scale | Latent (many shards) | — | Open |
| [M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer) | Medium | The snapshot transport trusts its temp file, a truncated transfer, and an unbounded peer | Scale / Security | Live (temp file); Latent (shared host; truncation; black hole) | — | Open |
| [M19](#m19-reader-inputs-have-no-size-limits) | Medium | Reader inputs have no size limits | Security / DoS | Latent (needs a caller) | — | Open |
| [M20](#m20-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) | Medium | Every connection signs in as SurrealDB root, and reads are not proved read-only | Security | Live | — | Open |
| [M21](#m21-the-http-client-reads-responses-whole-and-has-no-response-size-cap) | Medium | The HTTP client reads responses whole and has no response size cap | Security / OOM | Latent (bad node) | — | Open |
| [L1](#l1-default-root-credentials-and-plaintext-transport) | Low | Default root credentials and plaintext transport | Security | Latent (non-dev) | — | Open |
| [L2](#l2-numeric-environment-values-wrap-silently-and-configuration-knobs-accept-zero) | Low | Numeric environment values wrap silently, and configuration knobs accept zero | Robustness | Latent (misconfiguration) | — | Open |
| [L3](#l3-serve-handles-only-ctrl-c) | Low | `serve` handles only Ctrl-C | Robustness | Live | — | Open |
| [L4](#l4-the-dev-shape-is-seeded-into-every-deployment) | Low | The dev shape is seeded into every deployment | Architect / Deployment | Latent (production node ids differ) | — | Open |
| [L5](#l5-node-ids-sort-as-text) | Low | Node ids sort as text | Robustness | Latent (≥ 10 nodes) | — | Open |
| [L6](#l6-an-epoch-flip-opens-in_sync-copies-on-empty-databases) | Low | An epoch flip opens `in_sync` copies on empty databases | Robustness | Latent (all graph copies wiped) | — | Open |
| [L7](#l7-sql-text-and-node-responses-reach-the-log) | Low | SQL text and node responses reach the log | Security / info | Live | — | Open |
| [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner) | Low | Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry and a paused copy hangs the job runner | Performance / Async | Latent (partition) | — | Open |
| [L9](#l9-small-hardening-gaps) | Low | Small hardening gaps | Security / Robustness | Latent | — | Open |
| [L10](#l10-clusterensure-recreates-the-old-database-name-after-every-switch) | Low | `Cluster::ensure` recreates the old database name after every switch | Architect / Hygiene | Latent (any rebuilt copy) | — | Open |
| [L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets) | Low | The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets | Performance | Live | — | Open |
| [L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send) | Low | `query_json` makes three copies of every result set; items are cloned about eight times before the first send | Performance | Live | — | Open |
| [L13](#l13-small-postgres-sql-and-polling-costs) | Low | Small Postgres, SQL, and polling costs | Performance | Live | — | Open |
| [L14](#l14-a-refill-reads-every-_layout_item-row-with-its-body) | Low | A refill reads every `_layout_item` row with its body | Performance / Scale | Latent (large wiki) | — | Open |
| [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design) | Low | Design rules with no code, and `journal.rs` with no design | Architect / Conformance | Live (planned steps) | — | Open |

## Fix order

1. **C1** with **H3**. The only finding that silently diverges copies on an honest path, and the swallowed parse error that advances a copy whose data change never happened. Taken D1: no head rollback over a sent lsn; resend the same body until ack. Taken D2: a digest on the log row. Abort the apply task on timeout. Fail on an unparseable or malformed stored body.
2. **H1**, then **H2** and **M6**. Reply and error classification by variant feeds the refused, hole, and rebuild decisions everywhere else; it is local and makes the next fixes observable. Then the two ways one bad document takes a wiki's writes or its job loop down: the oversized-document wedge, and the panic / endless retry in `run_job`.
3. **H4**, **H5**, **H6**, **M1**, **M2**, **M3**, **M4**. Trust boundaries at the peer and the Postgres row edge: the identifier allowlist in `verify_rows`, reserved tables off limits to replayed bodies, a fence ceiling (D5), policy row validation, identifier and header validation, the body allowlist, the `rids` allowlist.
4. **H8**, **M7**, **M8**, **M9**, **M10**, **H9**, **M11**, **M12**, **M5**. Dead states and availability on the layout and the writer. Taken D3: fan out each chunk as it commits, and split at document boundaries. Then the dead-letter for refused shard entries (D6), repair retry, the catch-up refusal ladder, best-effort `rebuild_queue`, the lease reclaim in `serve`, the lease predicate on copy-state writes, the stranded `graph_jobs` row, and the guard marker.
5. **H11**, **H12**, **H13**, **H14**, **M13**. The log is the one resource the design leaves unbounded until step 14: a trim that lands, paged claim and rebuild reads, a byte bound on catch-up slices, the graph set's storage (D7, D9), and a bounded backlog.
6. **H10**, **M14**, **M15**, **H15**. Throughput. Taken D4: a per-node pool, live entries alone on the gated socket, maintenance on its own sockets. Then the reply echo and the per-send work, row-level notify triggers, and incremental chunk sizing.
7. **H7**, **M18**, **M19**, **M20**, **M21**, **L1**, **L4**. Before any non-loopback deployment: the probe, the snapshot transport, reader caps, least privilege, the HTTP client, the credentials, the seeded dev shape.
8. **C2** with **D8**. Decide, then quarantine; before step 14 gives a backup.
9. **M16**, **M17**, **L2**, **L3**, **L5**–**L15**. Correctness windows, polling costs, and cleanups.

---

## C1. A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there

**Severity:** Critical. **Role:** Architect. **When:** Live. **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack) ("That lsn stays the head and stays occupied by that body"), [scale.md — guarded write](../scale.md#guarded-write) (`already`). Code: `Writer::write` (the `rollback_head` branch), `Mover::settle_short`, `LaneCopy::send`, `LaneCopy::catch_up` (`applied >= job.to` returns `Ok`), `Mover::finish` (`applied = max(reached, to)`), `guard::script` (`already` compares `(lsn, fence)` only).

**Affects.** Two copies end at the same `(applied_lsn, applied_fence)` with different rows, permanently, and neither takeover nor the row verify can see it: `same_log_prefix` compares fences, `verify_rows` compares only copies at equal positions (which these are). The caller of the second body received `Ok`.

**Flow.**

1. Graph set, head `N-1`, fence `F`; X and Y are targets. Entry `N` with body B1 is queued on both lanes.
2. Y's node is busy (its socket gate is held by a catch-up read or a refill page). `LaneCopy::send` gives up after 8 s and returns `Transport("timed out")`; the detached apply task stays alive and later commits B1 at `(N, F)` on Y.
3. X answers with a connection reset. `committed` is empty and `is_tip` is true, so `Writer::write` calls `rollback_head`: the head returns to `N-1`; the caller gets `Err`; the job stays pending.
4. The probe catches Y up with `to = N-1`; `catch_up` reads Y at `N ≥ to` and returns `Ok(N)`; `finish` marks Y `in_sync` at `N`.
5. The job is re-run with body B2 (the document changed, or another job claimed first). `Writer::write` issues `N` again with `prev = N-1`, fence `F`. Y's guard answers `already`; X applies B2. `Ok(N)` is returned.

**Fix.** Follows [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) and [D2](#d2-who-checks-a-body-read-back-from-a-peer), both taken. The lsn stays occupied and the same body is resent until ack. The guard compares a digest, so a second body at that lsn cannot pass as `already`.

1. `Writer::write`: a transport miss on a sent lane is an unknown outcome. Do not call `rollback_head`. `settle_short` resends the same body until `ack` copies hold it. Roll the head back only when every target answered with a body rejection.
2. `LaneCopy::send`: a timeout after the entry left the socket is committed-unknown, not `Resend`. Abort the apply task on that timeout. The resend observes the late commit; it does not issue a second body at the same lsn.
3. `guard::script`, the D2 half: store a digest of the logged body on `_repl_log` (xxh3 of `statements` + `params`, bound by the writer) and compare it in the `already` branch. A mismatch throws `divergent`. Also raise `_repl:state.fence` to `$wfence` on the `already` path.
4. `LaneCopy::catch_up` and `Mover::finish`: a target found above `to` is not promoted silently. Set `applied = reached`, never `max(reached, to)`, and rederive the head from that copy.
5. **Test:** fault build, 3 graph copies, Z lagging. `DropReplyOnce` on Y and `DropConnection` on X for one entry. The write returns `Ok` only after the resend, and both copies hold that same body at the lsn. A later write of a different body receives the next lsn.

**Trade-offs.** The caller of a write with an unknown outcome waits for the resend loop instead of receiving an error at once. The set's gate is held for that wait.

**Decision:** [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) taken, [D2](#d2-who-checks-a-body-read-back-from-a-peer) taken.

**Also noted by the third pass.** `LaneCopy::send`'s 8 s timeout does not abort the spawned `apply`: the lane takes the next job while the old request may still complete on the old connection (step 2 above; the guard keeps it correct), so fix 2 keeps the `JoinHandle` and aborts it. And a `lane.send` failing mid-fan-out (Latent: a lane panic or `close_lanes`) leaves earlier lanes holding an entry the head then rolls back: the same rollback over a sent lsn, which the taken D1 removes.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) C1.

---

## C2. A silent survivor of a wiped graph majority is rebuilt from an empty reference and destroyed

**Severity:** Critical. **Role:** Architect. **When:** Latent (two of three graph copies wiped while the third is paused or `down` at the claim). **Status:** Open. [Back to summary](#issues)

**Where:** [Writer takeover](../scale.md#writer-takeover) and [Restore, case by case](../scale.md#restore-case-by-case) cover "every copy" and "one copy" only. Code: `Writer::load_set` (`restarted`), `Layout::open` (`flip_epoch`), `Mover::note_out` → `fail_at` → `Mover::rebuild` → `LaneCopy::snapshot` → `report_lost` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `GraphOwner::lost` in [project.rs](../../../../crates/venus-graph/src/project.rs).

**Affects.** The only remaining copy of acked graph history, including model edges that are not in git and have no backup before step 14.

**Flow.**

1. Copies A and B are wiped; C's node is `down` or paused. A new writer claims.
2. `load_set`: the read set is A and B (a majority for `ack` 2), both read "no row" → `restarted`, head 0, `owner.rebuild` (a no-op until step 14); `Layout::open` flips the shards to a new epoch. On an `ack > 1` set a copy outside the read set is not tracked as unseen.
3. C resumes. The first entry (lsn 1, prev 0) is sent to C too; C answers `divergent` (it holds 1..=1000 of the old history).
4. `note_out` → `common_against` (common point 0) → `fail_at(C, Divergent)` → `rebuild(C)` from A at L0 0: `report_lost` reads C's whole log and `lost` re-queues every job; the export of the empty A is imported into C's second database; the switch removes C's old database.

```mermaid
sequenceDiagram
    participant W as new writer
    participant A as copy A (wiped, at 0)
    participant C as copy C (survivor, holds 1..=1000)
    W->>A: fence, reference (0, 0)
    Note over W: restarted: head 0, shards to a new epoch
    W->>C: entry 1, prev 0, new fence
    C-->>W: divergent
    W->>C: report_lost: SELECT * FROM _repl_log, lost(all tags)
    W->>A: export (empty)
    W->>C: import, switch, remove old database
    Note over A,C: every acked entry and model edge is gone
```

**Fix.**

1. In `load_set`, when `restarted` is set for a commit set, record every configured copy outside the read set whose `repl_copy.applied_lsn` is above 0 as a survivor; `note_out`/`rebuild` refuse to rebuild such a copy, mark it `failed` with reason `survivor`, and log the export command.
2. Add `survivor` to `FailReason` and the `repl_copy_reason_check`; placement treats it like `version` (left alone).
3. Record the case in scale.md's restore table.
4. **Test:** live on `graph` with `GRAPH_COPIES=3` (`graph_copies.rs` harness): write five jobs, wipe G0 and G4, pause G5, take over; resume G5, write once; assert G5 still holds `_repl_log` 1..=5, its row is `failed`/`survivor`, `lost_jobs()` is empty, and the writer logged the export hint. Sketch kept as E17.

**Trade-offs.** The set stays on two fresh copies until an operator acts; a survivor row is never recycled automatically.

**Decision:** [D8. Keep or rebuild a silent survivor of a wiped majority](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority).

**Source:** [scale-audit-v2](./scale-audit-v2.md) C1.

---

## H1. Engine, I/O, and statement errors are classified by substring: engine errors count as body rejections and link words eject nodes

**Severity:** High. **Role:** Security. **When:** Live (the misclassification: E1, E9); Latent for the hole consequence (overlapping writes on one set plus a socket reset). **Status:** Open. [Back to summary](#issues)

**Where:** [Occupied lsn](./recover.md#3-occupied-lsn) ("A copy refused the body when its transaction failed with anything other than a guard reply, a transport error, or a resource error") and [Hole](./recover.md#4-hole) ("the hole is used only when every copy **rejected** the body"). Code: `SendError::from_query`, `transient_message`, `resource_message`, `query_json`, `query_json_last` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Writer::write` (`every_copy_rejected`, `queue_hole`), `Mover::on_body_error`, `repair` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `fail_kind`, `is_link` in [router.rs](../../../../crates/surrealastic/src/router.rs). The guard's own words are a sibling issue, [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text).

**Affects.** Every set, single-copy and `ack` 1 sets most; the router's node eligibility.

**Flow.**

1. A guarded `apply` is in flight and the node closes the socket (a restart, the 64 MiB cap of [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection), a memory kill). The SDK fails every pending request with `Db(Io(ConnectionReset))`.
2. `from_query` matches only the two substring lists; `I/O error`, `memory threshold`, `read-and-deletion-only` and `datastore transaction` are not in them, so the error is `SendError::Body` → `Reply::Refused` (E1: five of six engine texts → `Body`).
3. Nobody committed and a successor is already issued → `every_copy_rejected` is true → `queue_hole`. A copy that did commit the real body answers `already` to the hole and keeps a different body at the same `(lsn, fence)`: the silent divergence recover.md's "Limit" paragraph exists to prevent.
4. Another copy committed → `on_body_error` resend → `already` (one extra send); a second reset → `mark_refused` → the repair ladder → a snapshot or refill for a transport blip.
5. A node under memory pressure (`QueryBeyondMemoryThreshold`) or a full disk (`DbReadAndDeleteOnly`): `refused` → version same, schema same → rebuilt → refuses again → `failed` / `refused_again` permanently, where the design says a resource error leaves the copy `lagging` and retried with backoff.
6. The same lists cut the other way: "timed out" inside a body's own error text makes a genuine refusal look like a resource error, so the body is resent instead of `refused`.
7. `router::fail_kind` / `is_link` classify on the error text, which includes the whole query (`query_json_last` adds `query {sql}`): `THROW "connection closed"` → `Err("timeout")` and the node is ejected for 5 s; the next read of the set returns `behind` (E9). A `behind` whose query text contains a link word is reported as `timeout`. "connection" in any statement error ejects a healthy node.

**Fix.**

1. Classify by variant before text: `surrealdb::err::Error::{Io, Ds, Tx, TxFailure, QueryBeyondMemoryThreshold, DbReadAndDeleteOnly, TxRetryable, QueryTimedout, QueryCancelled}` → `Resource`; only `Thrown` and field-check errors → `Body`. Extend the text fallback with the 2.7 strings (`i/o error`, `memory threshold`, `read-and-deletion-only`, `datastore`), and match on the engine's error *kind* where the SDK exposes one (`surrealdb::Error::Db` variants), on a prefix otherwise.
2. `queue_hole` only on an explicit body rejection (`Body` whose text is a `Thrown`/field-check class), never on a transport-shaped `Db` error; everything else takes `rederive_head`.
3. The router classifies on the `SendError` variant as `link.rs` does; never include the query text in the chain that `fail_kind` sees (also [L7](#l7-sql-text-and-node-responses-reach-the-log)).
4. **Test:** unit test in `link.rs`: `SendError::from(surrealdb::Error::Db(surrealdb::err::Error::Io(ConnectionReset)))` is `Resource`, as are the three engine texts (E1 kept as the regression). Live (`fault`): `ack` 1, two copies, `RejectBodyAlways` on B, stop A's container while entry N is in flight and issue N+1; assert no `_repl_log` row tagged `hole` at N and A ends `lagging`. Router: E9 as a regression — the statement error is returned verbatim and the node stays eligible.

**Trade-offs.** A permanently failing engine error now backs off instead of being marked `failed`; an alert on "resource error for more than N minutes" covers that.

**Merges:** scale-audit-v2 H3 and L1; scale-audit L3.

---

## H2. One oversized document wedges a wiki's writes

**Severity:** High. **Kind:** Robustness. **When:** Live. **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) ("packs stay within `REPL_ENTRY_DOCS` and `REPL_ENTRY_BYTES`"), [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack). Code: `commit_chunks` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `LaneCopy::send` and `Mover::settle_short` in [writer.rs](../../../../crates/surrealastic/src/writer.rs), `project` in [project.rs](../../../../crates/venus-graph/src/project.rs).

**Flow.**

1. A document arrives whose heading bodies are, say, 30 MB in total (a generated or data file in the wiki). Nothing in `venus-graph` caps a `Doc`: `project` builds one item from it.
2. `commit_chunks` finds the item over `REPL_ENTRY_BYTES`. Its rule for that case is "one statement or item that is already over the byte cap is emitted alone", so the entry is created anyway, as a single transaction of 30 MB of SurrealQL text.
3. `LaneCopy::send` gives the apply 8 s (`link::dial` sets the same `query_timeout`). On a 1 GB node parsing and committing a 30 MB transaction with two BM25 indexes does not finish. The send is a transport miss; the server keeps executing.
4. The lsn is issued. If one copy committed and another did not, `settle_short` owns the lsn: it stays `occupied` and is resent every second to every copy that may still take it, each resend another 8 s timeout. If nobody committed, the head rolls back, the job returns an error, `graph_jobs` stays pending, and `serve` claims it again one second later.
5. Either way the wiki writes nothing else: `Writer::write` waits on the occupied gate for every later job, or every retry re-sends the same 30 MB. The server-side transactions pile up on the node.

**Fix.**

1. Cap one item at a fraction of `REPL_ENTRY_BYTES` (for example one quarter). `Layout::write` returns `item too large` for a larger item before any lsn is issued; `project` marks the document (an `index_error` on the page, as the schema already has) and projects the rest of the job.
2. Bound the occupied wait: after N resends with no copy committing, fail the write, roll the head back if the entry is the tip, and mark the copy `refused` for the ladder when its node answered with a timeout repeatedly.

**Trade-offs.** A document over the cap is not word-searchable until it is split upstream. That is better than a wiki that cannot write.

**With D1 taken.** The nobody-committed branch of step 4 changes shape: a transport miss no longer rolls the head back, so the entry is owned by `settle_short` and resent (one 8 s timeout per resend per copy) instead of being re-claimed every second. The wedge is the same, which is why the item cap and the bounded occupied wait of fix 1–2 are still needed.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) H2.

---

## H3. A malformed stored body is replayed as empty, skipped, or fails every refill, depending on the table

**Severity:** High. **Role:** Security. **When:** Latent (a `_repl_log.body`, `_layout_commit.items[]` entry, or `_layout_item.body` that is missing, not an object, a JSON `null`, or mangled by the `Display` fallback parser: hand edit, corrupt restore, an older writer). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — item table](../scale.md#item-table), [scale.md — the log](../scale.md#the-log). Code: `entries_from_log` (`Body::from_logged(…).ok().unwrap_or_default()`), `items_from` (`filter_map(… .ok())`), `ItemPages::next` (`Body::from_logged(…)?`) in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::from_logged` in [body.rs](../../../../crates/surrealastic/src/body.rs); `link::query_json`, `surreal_display_json`, `Disp::parse_string` in [link.rs](../../../../crates/surrealastic/src/link.rs). The sibling paths `item_from` and `ItemPages::next` propagate the error; `entries_from_log` swallows it and `items_from` skips it.

**Affects.** Every catch-up, refill, replay, and queue rebuild: a copy reports a position whose data change never happened, a document never reaches search, or a shard with no copy left cannot be rebuilt.

**Flow.**

1. `catch_up` and `repair_refused` read rows through `query_json`, which falls back to `surreal_display_json` (a hand-written parser of SurrealDB `Display` text that does not handle escaped quotes) when `surrealdb::value::from_value` fails.
2. **The log: replayed empty.** `entries_from_log` drops the parse error; the entry keeps its lsn, fence, and tag with zero statements. `link::apply` passes `accept_sql("")`; the target writes the log row with `body: {statements: [], params: {}}` and advances `applied_lsn`. Later catch-ups from that copy propagate it, and every later takeover treats it as current. `verify_rows` samples only the first 50 rows per table, so it may never notice.
3. **The commit queue: skipped.** A malformed `_layout_commit.items[]` entry is silently dropped by refills, replays and queue rebuilds: the doc never reaches search and the cursor moves on.
4. **The item table: everything fails.** One malformed `_layout_item.body`: pages are read unfiltered before `Fill::holds(key)`, so the hard error fails every refill of every shard — a shard with no copy left cannot be rebuilt.

**Fix.**

1. Make a `from_logged` failure skip the row and fail the job (`anyhow::bail!("logged body at lsn {lsn} does not parse")`), as `ItemPages::next` already does. One policy for all three tables: refuse loudly (a `failed` copy, or a marked set, with a reason and one log line per bad row); never substitute an empty body and never skip silently. `report_lost` reads a tag range and fails the snapshot if it cannot ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths)).
2. For rows that carry bodies, drop the `Display` fallback (re-read with `from_value`, or a typed `take`), or make `Disp::parse_string` honour `\'` and `\"` and refuse on a leftover.
3. **Test:** unit: `entries_from_log(&json!([{"id":"_repl_log:5","fence":1,"tag":"t","body":"garbage"}]), 1)` returns no entry (today one entry with an empty body). Integration: after a catch-up over such a row the target's `_repl_log:5.body` is not `{statements: []}`. Live: corrupt one `_layout_item.body` on the commit set, wipe a shard; the refill names the key and marks the set, and a bad `_repl_log.body` is never replayed as empty.

**Trade-offs.** A copy or a set with one corrupt row stops instead of limping, and the operator gets the row id. That is the correct outcome.

**Merges:** scale-audit-skilled H6; scale-audit-v2 M7.

---

## H4. `verify_rows` splices table names a peer returns into SQL sent to other copies

**Severity:** High. **Role:** Security. **When:** Latent (a compromised or badly buggy copy that is the lowest node id among a set's in-sync copies, since `verify_rows` picks the reference in node order). **Status:** Open. [Back to summary](#issues)

**Where:** Code: `Mover::verify_rows` and `Mover::schema_info` in [writer.rs](../../../../crates/surrealastic/src/writer.rs), `guard::quote_ident` in [guard.rs](../../../../crates/surrealastic/src/guard.rs), `Cluster::maint_raw` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs), `link::raw` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** One peer's `INFO FOR DB` answer becomes SurrealQL executed on every other in-sync copy of the set, with root rights, every `REPL_VERIFY_MS`.

**Flow.**

1. The reference copy answers `INFO FOR DB`; the `tables` keys are peer-controlled strings.
2. `verify_rows` keeps every key not starting with `_repl` and not `_layout_commit`, then builds `SELECT count() FROM {ident} GROUP ALL; SELECT * FROM {ident} ORDER BY id LIMIT 50;` with `ident = quote_ident(table)`.
3. `quote_ident` wraps a non-bare name in `⟨…⟩` and neither rejects nor escapes `⟩` or `;`.
4. `maint_raw` → `link::raw` runs the script on the reference and on every other in-sync copy; this channel has no `accept_sql`.
5. A key such as `_layout_rids⟩ GROUP ALL; DELETE _repl:state; SELECT * FROM ⟨_layout_rids` runs `DELETE _repl:state` on the healthy copy. An unbounded table list holds the probe task in 400 ms steps for as long as the peer likes.

**Fix.**

1. Take the table list from `writer.schema_of(set_id)` (statements this process applied), or filter names with `^[A-Za-z_][A-Za-z0-9_]*$` and skip anything else, logging once.
2. The same allowlist in `schema_info`, and a cap on tables per check.
3. **Test:** a fake node (lowest id, `in_sync`) returns a `tables` key as above; run `verify_now()`; assert the other copy keeps its `_repl:state` row and no `DELETE` reached it.

**Trade-offs.** A table created outside the log is no longer compared if it is not in the schema; such a table is itself a divergence that `repair`'s schema compare catches.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) H1.

---

## H5. A body read from a peer is replayed under the writer's fence with only the denylist

**Severity:** High. **Role:** Security. **When:** Latent (a compromised source copy chosen as catch-up source, or an owner body that names a `_repl*` table). **Status:** Open. [Back to summary](#issues)

**Where:** Code: `LaneCopy::catch_up`, `LaneCopy::snapshot`, `Mover::repair_refused` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `entries_from_log`, `replay_tail` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::from_logged`, `accept_sql` in [body.rs](../../../../crates/surrealastic/src/body.rs); `link::apply` and `link::run_body` in [link.rs](../../../../crates/surrealastic/src/link.rs); `http::import` in [http.rs](../../../../crates/surrealastic/src/http.rs). The denylist itself is tracked as [scale-audit M6](./scale-audit-pass1.md#m6-the-body-rule-is-a-denylist-of-four-patterns); this issue is the replay sink.

**Affects.** A peer's stored body can delete a target's `_repl:state` or `_repl_log` rows, leaving the copy at position 0 in a catch-up loop with the log pinned, or rewrite its data under the writer's own fence. A snapshot dump is root-executed SurrealQL from the source node.

**Flow.**

1. `catch_up` reads `SELECT * FROM _repl_log:{from}..={end}` on the source; `entries_from_log` rebuilds each row with `Body::from_logged`, which applies no builder checks and no `define()` DDL-only gate.
2. `LaneCopy::send` → `link::apply` runs `accept_sql` (the denylist) and splices the statements into the guarded script before `UPDATE _repl:state`.
3. `DELETE _repl:state;` passes. The trailing update matches nothing: the copy loses its fence and position, reports `(0, 0, 0)`, the next entry answers `gap at 0`, and catch-up restarts from 1 onto the same entry.
4. Separately, `snapshot` exports the source as SurrealQL text and `http::import` posts it with the root credentials; a dump can `USE NS/DB` anywhere on that node.

**Fix.** Follows [D2](#d2-who-checks-a-body-read-back-from-a-peer), taken. The writer checks a body read from a peer before replay. The guard is not the only check.

1. In `link::apply` and `link::run_body`, refuse a statement whose first tokens name `_repl`, `_repl_log`, `_layout`, `_layout_item`, `_layout_commit`, or `_layout_rids`. Apply the `define()` head rule to logged DDL.
2. A snapshot is peer data too. Import with a user scoped to the built database's namespace rather than root, and reject dump lines that start with `USE`, `DEFINE USER`, or `REMOVE`.
3. Compare the log-row digest from the C1 fix when the body is replayed or resent. A mismatch is `divergent`, not `already`.
4. **Test:** plant a `_repl_log` row on the source whose body is `["DELETE _repl:state;"]`, lag the target, run `catch_up`. The target keeps its `_repl:state` row and the job ends as a refusal.

**Trade-offs.** A stricter replay gate can refuse an entry an older release wrote. That copy goes to `refused`, which the repair ladder already handles.

**Decision:** [D2](#d2-who-checks-a-body-read-back-from-a-peer) taken.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) H2.

---

## H6. A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever

**Severity:** High. **Role:** Security. **When:** Latent (one corrupted or hostile copy in the read set, any copy). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (the fence is a high-water mark), recover review [L8](./recover-spec-review.md#l8-a-postgres-restore-stops-every-claim-until-the-fence-catches-up) (the raise exists for a Postgres restore). Code: `Writer::fence_read_set`, `fence_one`, `StoredFence` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Cluster::claim_with`, `Cluster::fence_past` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); `store::raise_fence`, `store::claim_lease` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Affects.** The wiki's lease can never change hands again (every later `claim_lease` overflows), or `Layout::open` never returns.

**Flow.**

1. `fence_read_set` parses `_repl:state.fence` from a copy; any value above the claim's fence becomes `StoredFence { stored }`.
2. `Cluster::claim_with` → `fence_past` → `store::raise_fence` sets `fence = GREATEST(fence, stored) + 1` with no ceiling; `FENCE_CATCH_UP_TRIES` bounds the number of raises, not their size.
3. A copy answering `i64::MAX − 1` puts the lease at `i64::MAX`. Monotonic and permanent: the next holder change computes `fence + 1`, which overflows, and every later claim errors until an operator edits Postgres.
4. In the same loop, a copy that accepts the fence write and then answers the re-read with a different `applied_lsn` yields `FenceCopy::Moved`; the loop skips its sleep while `moved` is true and has no iteration bound.

**Fix.**

1. Refuse to raise past `current + (1 << 20)` or past `i64::MAX - 1`; fail the claim with a clear error and leave the lease alone.
2. Bound `Moved` per copy by `REPL_DOWN_MS`, then treat the copy as unseen and continue with the rest, as `admit_unseen` does.
3. **Test:** a fault hook makes one copy's state read return `fence: 9223372036854775806`; assert `repl_lease.fence` stays far below `i64::MAX` and a second holder can claim after `expire_lease`. A copy whose `applied_lsn` changes on every read: assert `Layout::open` returns within `REPL_DOWN_MS + 1 s`.

**Trade-offs.** A genuine restore from a backup whose fence is more than the cap above the lease needs an operator; that is the right place for one.

**Decision:** [D5](#d5-what-bounds-a-peer-supplied-fence).

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) H5.

---

## H7. The health probe rejects hostnames and TLS URLs and needs an IP literal

**Severity:** High. **Role:** Cross-role. **Kind:** Design. **When:** Latent in dev; blocks the documented TLS and multi-host setup (any `repl_node.url` that is not a bare `IP:port` or `http://IP:port`: a container or DNS name, or the `wss://` form scale.md designs for production). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — protocol](../scale.md#protocol) ("TLS (`rustls`) when a node is on another host"), [scale.md — failure detection](../scale.md#failure-detection) (probe: `GET /health` plus one row), [scale.md — placement](../scale.md#placement) ("Production zone is the host"). Code: `probe`, `node_ready` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); consumers `Inner::probe_urls`, `cursor`, `cursor_answered`, `oldest_commit`, `refill_trimmed`, and `probe_node` in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs). Related: `tls_config` and `dial` in [link.rs](../../../../crates/surrealastic/src/link.rs); the `REPL_TLS_CA` comment in [config.rs](../../../../crates/surrealastic/src/config.rs).

**Affects.** Every set on every node: writes, reads, placement, refills.

**Flow.**

1. A node row carries `http://surreal-search-0:8000` (a service name, as inside a Compose network), `wss://graph-1:8000`, or `https://10.0.0.5:8000` (TLS, as scale.md asks for another host).
2. `probe` strips only `http://` and `https://`, then requires `addr.parse::<SocketAddr>()`. A host name is not a `SocketAddr`; a `ws://` prefix fails too. It returns `false` without opening a socket (E16: `true` for `IP:port` and `http://IP:port`; `false` in microseconds for `ws://`, `wss://`, `localhost`, `http://localhost`). An `https` URL would be spoken to in plaintext even if it parsed.
3. `Inner::probe_urls` stores `false` for the node on every tick. `Inner::probe_set` then calls `mark_down` for each of its copies: `lagging` in memory and Postgres, no catch-up. The monitor counts three misses → `suspect`, then `down` for every node after `REPL_DOWN_MS`.
4. `Writer::write` finds no target, the router's `eligible` finds no copy, refills report "no copy to refill": a complete outage while the servers are healthy. `link::dial` and `http::Request::new` accept names and `wss://`, so only the probe is wrong.
5. Two neighbours. `tls_config("")` fails on the default empty `REPL_TLS_CA`, although the comment in `config.rs` promises web PKI roots, so `wss://` never works without a CA file. And `link::dial` treats only `wss://` as TLS and strips every other scheme before `Surreal::new::<Ws>` — `https://` is dialed as a plaintext `ws://` to a TLS port — while `http::Request::new` uses rustls for `https://`: the same node URL takes two transports. It fails closed, but it should be a refusal.

**Fix.**

1. Probe over the same stack the data path uses: make `probe` resolve the host (as `http::exchange_to` does with `TcpStream::connect((host, port))`), strip `ws://`/`wss://`, and speak TLS for the secure forms — or drop the raw TCP probe and use `GET /health` through `http::Request`, or the one-row `_repl:state` read on the monitor's own connection.
2. `tls_config`: an empty path means the default web PKI roots (or fail at `Config::from_env` with a clear message). `dial`: map `https://` to `Wss`, or refuse unknown schemes with an error that names the downgrade.
3. Refuse a `repl_node.url` at `add_node`, `join_node`, and `seed_nodes` whose scheme is not one of `http`, `https`, `ws`, `wss`, and log which probe the URL will get.
4. **Test:** unit test in `layout.rs` against a listening socket: `node_ready("localhost:{port}")`, `node_ready("ws://127.0.0.1:{port}")` and the `wss://` form behind the test CA used by `live::tls` all return `true` (E16 as the regression); `link::dial("https://…")` returns an error naming the downgrade.

**Trade-offs.** A DNS lookup and possibly a TLS handshake per probe tick per node; one connection can be kept, as the monitor already does for its read. Negligible at 1 s. None otherwise.

**Merges:** scale-audit H1; scale-audit-v2 H1; scale-audit-skilled L1 (the `https://` bullet).

---

## H8. A job larger than one entry strands its committed chunks off every shard

**Severity:** High. **Role:** Architect. **When:** Live (a job over `REPL_ENTRY_DOCS` items or `REPL_ENTRY_BYTES` whose later chunk fails — above all a repeating error such as `key collision`). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) step 1 ("One entry on the commit set … the `_layout_item` upserts and deletes"; "Not acked (or `key collision`): the call fails, and nothing is sent to a shard"). Code: `Layout::write`, `commit_chunks`, `rebuild_queue` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::split_bytes` in [body.rs](../../../../crates/surrealastic/src/body.rs); `project` in [project.rs](../../../../crates/venus-graph/src/project.rs) and `run_job` (`mark_failed` on `repeats`) in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs).

**Affects.** Items of the committed chunks are absent from word search until a refill or a takeover replay that never comes; the invariant "search is behind the graph or equal to it" is broken. If a statement-boundary cut fell inside one document, that document is deleted from the graph between the chunks.

**Flow.**

1. `project` builds one body for 300 documents; `commit_chunks` emits two entries (256 items, 44 items), or `split_bytes` cuts a 4 MiB body between one document's `DELETE page` and its `UPSERT`.
2. Chunk 1 (lsn 10) acks: `_layout_item` rows, `_layout_commit:10`, and part of the graph statements land.
3. Chunk 2 fails: `Layout::write` returns `Err` before `fan_out`, so no shard hears of lsn 10 and the in-memory queue never learns of it. `run_job` leaves the job pending (or `failed` on `key collision`).
4. The job is released; if it is re-run, the same bodies re-commit (idempotent). If the failure repeats, the row is marked `failed`, and the docs of chunks 1..k−1 are on the graph and on no shard.
5. The next successful write fans out only its own commit and moves each shard's cursor past 10; `lag()` reports 0; `rebuild_queue` at takeover starts after the cursor. Those docs are absent from `@@` until a writer restart replays `_layout_commit`.

```mermaid
flowchart LR
    P["project: 300 docs"] --> C1["chunk 1 (lsn 10): acks"] --> C2["chunk 2 (lsn 11): fails"]
    C1 -.->|"today: no fan_out until all chunks"| G["_layout_commit:10 on the graph; shards never receive it"]
    C2 --> E["Err → job pending/failed; next write's fan_out moves cursors past 10"]
    C1 ==>|"taken: fan out per chunk"| S["shards apply lsn 10's items (search behind, not missing)"]
```

**Fix.** Follows [D3](#d3-is-a-job-larger-than-one-entry-one-unit), taken. A committed chunk stands on its own. The job is not one unit that fans out only at the end.

1. `Layout::write` fans out each chunk's items as soon as that chunk commits (at the least, it fans out every committed chunk under its own lsn before returning the error). A failure on a later chunk leaves the shards behind, not missing the earlier chunk.
2. `Body::split_bytes` cuts only at document boundaries, so one document's `DELETE` and `UPSERT` stay in the same chunk. Pre-validate the whole job (key collision, document ids) before the first chunk.
3. **Test:** 300 items with `REPL_ENTRY_DOCS = 256`. `RejectBodyAlways` on the second commit-set entry: the shards hold the first 256 items. Live (`layout_live` harness): a 300-item write whose 260th item collides on `key`; the shard copies hold chunk 1's items and the cursor is at chunk 1's lsn.

**Trade-offs.** Search may sit one chunk behind the graph until the next chunk commits. `Layout::write` interleaves the chunk loop and the fan-out. Shard entries per chunk instead of one per job; a re-run re-projects the same docs, as the design already assumes.

**Decision:** [D3](#d3-is-a-job-larger-than-one-entry-one-unit) taken.

**Merges:** scale-audit-skilled H3; scale-audit-v2 M2.

---

## H9. `serve` never reclaims a writer lease and opens layouts before the router and monitor

**Severity:** High. **Role:** Architect. **When:** Live (two `serve` processes, or any writer that receives a real `fenced` reply or `StoredFence`). **Status:** Open. [Back to summary](#issues)

**Where:** [README — Running `venus-graph serve`](./README.md#running-venus-graph-serve): "The others take a writer lease or `monitor` over within one lease (10 s) after a process stops" and "stands by for … any writer lease that expires". Code: `serve` and `main` in [project.rs](../../../../crates/venus-graph/src/project.rs) / [main.rs](../../../../crates/venus-graph/src/main.rs); `Writer::write` bails "writer stopped" forever once `stopped` is set; `Monitor::run` is the only role that retries its lease.

**Affects.** Write availability per wiki after failover; `graph_jobs` consumption; reads and monitoring for every workspace during start-up.

**Flow.**

1. Process B starts while A holds `writer:{ws}`: `open_writer_with` returns `None`; `main` skips that slot every second. A dies. Nobody ever claims: `graph_jobs` rows accumulate until an operator restarts a process.
2. Variant: A is fenced. Its `Layout` stays alive with `stopped = true`; every job fails "writer stopped" and is released; nothing re-opens it (its background tasks keep running, see [M11](#m11-copy-state-writes-are-not-lease-guarded-and-a-fenced-layout-keeps-writing)).
3. Start-up: `serve` opens layouts sequentially and starts the router and monitor only afterwards; `fence_read_set` loops without a deadline until `copies − ack + 1` copies answer. One workspace whose graph set has only a reachable minority (the step-13 "Quorum wait" case at start) blocks `Layout::open` forever, so this process routes no reads for any workspace and never takes `monitor`.

**Fix.**

1. In `main`, for each `None` or stopped slot, drop the layout and re-run `open_writer_with` on a backoff of at least `renew`, one attempt per workspace at a time; expose `Layout::is_stopped`.
2. `serve`: start `Monitor` and `Router` first, then open workspaces concurrently; a workspace without a quorum waits in the background with its lease renewed, exactly as its writes wait.
3. **Test:** live: `serve(a)` then `serve(b)` for one workspace; drop A and expire the lease; assert within 15 s that `repl_lease.holder` is B and `project` on B's layout commits. Second test: with only one graph copy reachable, `serve` returns and `search` answers within one lease while the open is still waiting.

**Trade-offs.** One claim statement per workspace per backoff while the lease is held elsewhere, the same cost the monitor already pays.

**Source:** [scale-audit-v2](./scale-audit-v2.md) H2.

---

## H10. One gated socket per node serialises every wiki's writes and reads

**Severity:** High. **Role:** Performance. **When:** Live (the serialisation, the throughput bound, and cross-wiki interference from the first day; the timeout consequences need a busy or paused node — E12). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — protocol](../scale.md#protocol) ("One connection per node per process, requests multiplexed"), [scale.md — roles](../scale.md#roles) ("Write throughput grows with wikis"), [scale.md — failure detection](../scale.md#failure-detection) (timeouts everywhere else). Code: `Conn { gate: Mutex<()> }` and every query function in [link.rs](../../../../crates/surrealastic/src/link.rs) (`apply`, `ensure`, `run_body`, `log_fences`, `query_json`, `query_json_last`, `exec`, `raw`), `Cluster::conn` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs), `Router::spawn_query`, `read_set`, `stop_read`, `drop_node` in [router.rs](../../../../crates/surrealastic/src/router.rs), `read_commits`, `ItemPages::next`, `build_copy` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `LaneCopy::send`, `rederive_head`, `common_against` in [writer.rs](../../../../crates/surrealastic/src/writer.rs). The count-bounded batch is [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) and the dial timeout and single-flight are [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner); this issue is the socket itself.

**Affects.** Throughput to a node from one process is one query at a time regardless of wiki count; shard write parallelism, read latency (the hydrate budget of 100 ms), claim reads, the write loop, the probe task, placement.

**Flow.**

1. Every query holds `conn.gate` across its await, because each script starts with `USE NS … DB …` (per-connection session state). All writers and the router in a process share one `Conn` per node. The SDK multiplexes RPCs by id; measured through `raw`, eight concurrent `SLEEP 500ms` on one node took 4.04 s (E12; about 0.5 s if multiplexed).
2. A refill for wiki A writes page after page through `run_body` on search node 1's gate; a catch-up for wiki B reads 500-entry batches on graph node 0's gate. Both shards' entries to one search node apply one after another.
3. Wiki C's `@@` read for a shard on node 1 queues behind that write; after 2 s `read_set` calls `stop_read` → `eject(node)` and `drop_node` → `Cluster::disconnect`, which drops the socket every wiki's writer lanes use for that node.
4. A live write queued behind a slow query for over 8 s fails inside `LaneCopy::send` before it has been sent, detaching an apply task that still commits later: the input to [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there).
5. Claim reads (`read_one`, `state_row`) are wrapped in 400 ms **including the gate wait**: a copy busy with another set's entry reads as `Miss`; two misses make an `ack 1` claim drop it.

**Fix.** Follows [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket), taken. A few sockets per node, split by job. Not one socket per database.

1. Live entries stay alone on the gated socket. Move catch-up range reads, `_layout_commit` and `_layout_item` pages, refill `run_body` writes, retention, the row verify, and router reads onto `maint_conns`.
2. A small per-node pool carries that maintenance traffic. State the per-node throughput bound in scale.md. Do not key a live `Conn` by (node, database).
3. Start the lane's 8 s timeout when the query is sent, after the gate, not when the job is dequeued. Take the claim reads' gate wait out of their 400 ms budget.
4. On a read timeout, eject the node for routing only. Do not disconnect the socket the writer lanes use.
5. `rederive_head` and `common_against` must never run unbounded on the write path ([L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner)).
6. **Test:** hold node 1's maintenance socket with a 2 s `run_body` for one set while `router.read_set` runs on another set with a 300 ms timeout. The read completes, and `cluster.dials()` for the live socket does not change. E12 as a regression: eight concurrent `SLEEP 500ms` through the pool finish under 1.5 s.

**Trade-offs.** One more dial per node for the maintenance pool. Connections stay bounded per node. A read timeout no longer drops the socket a live entry is waiting on. The v2 pass proposed removing the gate altogether because every script carries its own `USE`; whether the server interleaves the statements of concurrent requests on one socket (so that a later `USE` could switch the session under an earlier request) was not measured, so the gate stays on the live socket until that is probed.

**Decision:** [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) taken.

**Merges:** scale-audit-skilled H4; scale-audit-v2 M9.

---

## H11. Retention scans and trims under a 400 ms cap inline on the write path, so a trim of more than a few thousand rows never lands

**Severity:** High. **Role:** Cross-role. **When:** Live once a trim range covers more than a few thousand `_repl_log` rows (the first retention run after a restart, which deletes everything every copy has applied; the first run after a copy catches up from an outage; or a set past ~5 000 entries between runs). Latent for the age cut and the row verify on a long log. **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — the log](../scale.md#the-log) ("`WHERE lsn > $x` on a field scans the table … Both are refused"), [scale.md — log retention](../scale.md#log-retention), [Retention](./recover.md#9-retention). Code: `Mover::retain` (`DELETE _repl_log:..=` and `DELETE _layout_commit:..=`), `aged_through`, `Mover::note_written`, `Mover::finish`, `Mover::verify_rows` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Cluster::maint_raw` / `maint_json` (every statement under `timeout(PROBE_DIAL /* 400 ms */)`) in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); `layout::ensure_one` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Writer::load_set` (`trimmed: 0` on every claim).

**Affects.** Every trimmed set (all shard sets), search-node disk on a 1 GB cap, the 30 s row check, schema changes on a busy copy.

**Flow.**

1. 12 000 entries on a scratch set; `retain` computes `DELETE _repl_log:..=11999`. The repo's own measurement is about 80 µs per row (7.9 s per 100 000, recover.md step 6). A set with 800k applied entries restarts its writer with `SetRt.trimmed = 0`: the claim's `retain_scheduled` issues the whole range per copy.
2. `maint_raw` gives up at 400 ms and drops the socket; `deleted_ok.is_err()` leaves `set.trimmed` unchanged; `retain` still returns `Ok(())` (E6: two calls, 1.0 s each, `trims +0`, all 11 998 rows still present). SurrealDB cancels the statement when the client goes away, so the same delete is re-issued by every trigger and never lands. `REPL_LOG_RETAIN` and `REPL_LOG_RETAIN_SECS` cannot be enforced; the node fills → `no space left` → red.
3. Every 500 committed entries `note_written` runs `retain` inline on the write path: `aged_through` sends `SELECT VALUE id FROM _repl_log WHERE at < time::now() - … ORDER BY id DESC LIMIT 1` to each copy serially. `_repl_log` has no index on `at`, so on a busy set the statement examines the whole table, against the "no field scan" rule; past a few tens of thousands of rows it exceeds 400 ms and returns 0, so the 24 h limit is silently dead on exactly the sets that need it, and the scan is repeated.
4. `verify_rows`' `count()` on a large table (2 + 2 × tables statements, 19 tables on a graph set) exceeds the same bound and the comparison is skipped every tick.
5. `ensure_one` silently skips a copy whose DDL exceeds 400 ms, which then refuses the first body that needs it.

**Fix.**

1. Trim in bounded ranges (`DELETE _repl_log:{from}..={to}` of at most `REPL_CATCHUP_BATCH` rows per statement, looping and recording `trimmed` after each range) on a socket without the probe cap: give retention, the row check, and schema DDL their own budget on the maintenance connection (for example `IO_TIMEOUT`, 120 s). Count a maintenance timeout as an error (log it once per set).
2. Derive the age cut without a scan: `at` is monotone in lsn, so point-read `at` at `trimmed + 1` (binary-search with a few point reads, or walk down from the head in key-range pages `_repl_log:{head − 500}..={head}` selecting `id, at`), or keep an lsn → time ladder in `SetRt`; or skip it when the head row's `at` is younger than the limit.
3. Spawn retention from `note_written` and `finish` (one in flight per set, coalesced), never inline on the write path.
4. Compare `count()` per table separately so one slow table does not void the row check ([L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets)).
5. **Test:** seed 200k `_repl_log` rows, `retain_log = true`, call `writer.retain(set)`: today it returns after 400 ms per copy with `aged = 0` and `maint_dials()` grows; after, it returns in under 20 ms and no statement contains `WHERE at <`. E6 as a regression: 12 000 entries, one `retain`, `log_ids(1..=11998)` empty and `trims()` increased; `EXPLAIN` on the age query shows a key-range iterator. `slow_maintenance(node, 600 ms)` then two `retain` calls: the second must not re-send the same range.

**Trade-offs.** Ranged deletes cost more round trips on a large backlog; a long delete holds RocksDB work on the node for longer, and bounded ranges spread it.

**Merges:** scale-audit-skilled M2; scale-audit-v2 H7.

---

## H12. Whole-log reads on the claim and rebuild paths

**Severity:** High. **Role:** Cross-role. **When:** Latent (a graph log past roughly 64 MiB, or past ~10⁵ entries for the timeout path; the graph log is never trimmed in `serve` before step 14). **Status:** Open. [Back to summary](#issues)

**Where:** [Divergence](../scale.md#divergence) and [Detect](./divergence.md#2-detect) ("rows retention already deleted do not matter", found "walking down from that tip"). Code: `report_lost` (`SELECT * FROM _repl_log;`), `Writer::fences_through` (`log_fences(…, 1, tip)`) with callers `tail_of`, `prefix_of`, `common_against` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `link::log_fences` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Every claim of a non-shard set (`Layout::open`, every takeover), every divergent commit-set rebuild, `lost` and `GraphOwner::requeue`.

**Flow.**

1. A graph copy is `failed` as divergent; `rebuild` → `LaneCopy::snapshot` → `report_lost` reads the copy's entire log, bodies included, into memory, then keeps only `entry.tag` for `lsn > common`.
2. Past the SDK's 64 MiB message cap the read resets the connection (then [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) names it a refusal); below it the reply is rendered, cloned and parsed (4–5× the log in memory). The snapshot fails before the export; the copy stays `failed`; a write short of `ack` waits in `settle_short` forever; `lost` is never called.
3. At a claim, `elect_reference` → `tail_of` reads both copies' logs from lsn 1 (six whole-log reads for three copies) while `common_point` needs only `lag + 1` rows; when the read fails, `Tail::Unreadable` is treated as `Tail::Agree`, so a longer divergent tip passes as "only behind" until its next write answers `divergent`.

**Fix.**

1. `report_lost`: `SELECT tag FROM _repl_log:{common + 1}..=` in `REPL_CATCHUP_BATCH` pages; fail the snapshot if a page cannot be read.
2. `tail_of` / `prefix_of` / `common_against`: page downward from the tip (`_repl_log:{tip − 500}..={tip}`) and stop at the first shared fence; treat only a confirmed read as `Agree`.
3. **Test:** live on `graph`: 2 000 entries of 10 KB on a scratch commit set, one entry on B only under the old fence, take over on A with the snapshot held at `Export`; assert `lost` is called once with exactly that tag and the rebuild finishes under 2 s. Second: 20 000 small entries, B misses the last; time `cluster.claim` under 300 ms.

**Trade-offs.** More round trips when two logs share nothing (rare); bounded by `REPL_LOG_RETAIN`.

**Source:** [scale-audit-v2](./scale-audit-v2.md) H4.

---

## H13. Catch-up reads a whole batch of bodies by count through the live socket, and a slice over 64 MiB resets the connection

**Severity:** High. **Role:** Security. **Kind:** Performance / OOM. **When:** Live (the gate hold and the memory copies on any catch-up); Latent (a slice over 64 MiB: 500 entries averaging more than ~128 KiB, or any large backlog of big docs). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — catch-up](../scale.md#catch-up) ("at most `REPL_CATCHUP_BATCH` (500) entries per range read"), [scale.md — protocol](../scale.md#protocol) ("one connection per node per process, requests multiplexed"). Code: `LaneCopy::catch_up` (`SELECT * FROM _repl_log:{from}..={end}` with `end = from + 500`), `report_lost`, `log_fences`, `read_commits`, and `entries_from_log` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Conn`, `query_json`, and `dial` (`SdConfig::new()` with the SDK's default `max_message_size` of 64 MiB) in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Any copy that falls behind on a set with large entries; the source node's shared connection, every live send on it, and every other set's entries to that node.

**Flow.**

1. A copy falls behind. Its catch-up reads `SELECT * FROM _repl_log:{from}..={from + 499}` from the source over `Cluster::conn`: the same cached WebSocket that carries live entries for every set this writer has on that node.
2. The batch is bounded by count only. Entries may be up to `REPL_ENTRY_BYTES` (4 MiB) each, so one read can be 2 GB of rows. Copy B, 20 entries of 3.9 MiB behind, reads `1..=20` (E4): the reply (about 78 MB) exceeds the SDK's 64 MiB inbound message cap, tungstenite reports a capacity error, and the SDK resets the connection and fails every in-flight request on it. The job returns `catch-up source read` and `finish` leaves B `lagging` with backoff. The same slice is retried forever: B stayed at `(0, 0, 1)` for the whole window with `catch_up_reads = [(1, 20)]`, while 17 entries (under the cap) caught up in 21 s.
3. Each retry also drops the source node's shared socket, failing live sends to every copy on that node.
4. Below the cap the batch is still materialised several times before the first entry is sent: the SDK `Value`, a clone of it for `from_value`, the `serde_json::Value`, the `rows.clone()` in `entries_from_log`, the parsed `Body` per entry, and the `logged()` JSON bound again on each send ([L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send)).
5. Meanwhile `Conn.gate` (one mutex per node) is held for the whole read: live entries to every other set on that node wait behind it, time out after 8 s, and their copies go `lagging`, which starts more catch-ups ([H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads)).
6. `report_lost` (whole log with bodies) and `log_fences(1..=tip)` (whole log) sit on the same gate; both are [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths).

**Fix.**

1. Page catch-up by bytes as well as count: read ids first (`SELECT id FROM _repl_log:{from}..={to}`), then bodies in windows under a byte budget (`REPL_CATCHUP_BYTES`, a new default of 16 MiB, or `8 × REPL_ENTRY_BYTES`), selected with `SELECT id, tag, body` and streamed, applying each window before reading the next.
2. Read `_repl_log` ranges on the maintenance connection (`maint_conns`), never on the live socket, so a bulk read cannot delay an entry ([D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) taken, [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads)).
3. Parse one entry at a time and drop the raw rows before the next page is read.
4. Set `WebsocketConfig::max_message_size` explicitly in `dial` and record the value in scale.md's defaults as a design constant.
5. **Test:** E4 as a regression: 20 entries of 3.9 MiB, B lagging, `catch_up` → B reaches `in_sync` within 30 s.

**Trade-offs.** A bytes bound means a page of large entries holds few of them; catch-up takes more round trips, each of them small. Nothing against never catching up.

**Merges:** scale-audit H3; scale-audit-v2 H5.

---

## H14. The graph set stores every item body four times per commit, and neither `_repl_log` nor `_layout_commit` is ever trimmed

**Severity:** High. **Role:** Architect. **Kind:** Scale. **When:** Live (every commit); Latent (weeks of `serve` on a 1 GB node cap). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — item table](../scale.md#item-table), [scale.md — log retention](../scale.md#log-retention) ("`_layout_commit` is the shards' queue, so it has its own floor … bounded by the same limits"; "A graph commit set is not trimmed before step 14"), [Retention](./recover.md#9-retention) (`serve` "does not trim graph commit sets"). Code: `push_item`, `push_manifest`, `Layout::write` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Mover::retain` (`if set.commit && set.row.pool == "graph" && !trim_graph { return Ok(()) }` runs before the `commit_through` computation) and `Mover::alert_log_size` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** Graph volumes on the search nodes' 1 GB cap and 64 MB block cache; the log-size alert.

**Flow.**

1. A job projects a document. `project` builds one search item whose `body` is the document's shard rows.
2. `push_item` binds that body once (`UPSERT _layout_item:{key} … body: $p`). `push_manifest` binds every item's body again into the `_layout_commit` row.
3. Both statements, with their bound parameters, are the commit entry's `Body`. The entry is written to `_repl_log` on the commit set (the statements and the parameters, so the body a third time) and then executed (the `_layout_item` row and the `_layout_commit` row: the body twice more). Every item body is stored four times per commit.
4. `_layout_item` keeps the current version. `_layout_commit` is trimmed to the lowest shard cursor on shard sets, but on a graph commit set `retain` returns early for both tables: `_layout_commit` grows by the full item list of every commit forever, and `_repl_log` on a graph set keeps every version of every document's search projection until step 14, at twice its size. The lowest-cursor floor and the retain limits never apply on the graph set.
5. `alert_log_size` counts `_repl_log` entries (`head − trimmed`) against `REPL_LOG_ALERT` (5M) and ignores `_layout_commit`. A wiki with large documents fills the graph node's disk long before it has five million entries, and nothing measures bytes.

```mermaid
flowchart LR
    J[graph_jobs job] --> C[commit entry on the graph set]
    C --> L[_repl_log lsn: body + _layout_item upserts]
    C --> Q[_layout_commit lsn: every item body]
    C --> I[_layout_item key: current body]
    L -.->|waits for step 14 archive| X[(kept)]
    Q -.->|today: also kept forever| X
    Q -.->|D9: floor = lowest shard cursor, limits| D[(DELETE range)]
```

**Fix.**

1. Measure bytes, not entries: `REPL_LOG_ALERT_BYTES` on the writer, checked from `_repl_log` row sizes at retention time (one aggregate on the maintenance connection), and count `_layout_commit` in the alert; alert on bytes or entries, whichever comes first.
2. Split `retain`'s early return: run the `commit_through` / `layout_commit_through` computation and the `DELETE _layout_commit:..=` for graph sets, keep `_repl_log` whole until step 14 ([D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14)). Safe because a shard behind the oldest `_layout_commit` is refilled from `_layout_item` by design, and a point-in-time restore replays `_repl_log`, not the queue.
3. Until step 14, write `_layout_commit` items without the `body` and let a refill or a replay take the body of each key from the `_repl_log` row of that commit (one read per commit, paged). If that is too slow, keep the body in `_layout_commit` and drop the `_layout_item` upsert's copy from the log by making `_layout_item` a projection of `_layout_commit` ([D7](#d7-store-each-item-body-once-on-the-commit-set)).
4. Raise the graph node's share of the budget in the plan's capacity notes: the graph node holds graph rows plus four times the search projection's history, on the same 1 GB memory cap and 64 MB block cache as a search node.
5. **Test:** live with `trim_graph = false`: 20 commits on a scratch commit set, `layout.retain()`, `_layout_commit:1..=19` gone on every graph copy and `_repl_log` untouched.

**Trade-offs.** Fix 3 trades a read per commit on refill for 25 % less disk and log. Ranged deletes cost more round trips on a large backlog. None for the alert.

**Decisions:** [D7](#d7-store-each-item-body-once-on-the-commit-set) (store each item body once on the commit set), [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) (trim the commit queue on graph sets before step 14).

**Merges:** scale-audit H4 (with its decision D1); scale-audit-v2 M1.

---

## H15. Commit chunking is quadratic in items and statements: past 256 items about 16 ms per item

**Severity:** High. **Role:** Performance. **When:** Live (seconds of CPU on a job of a few hundred real documents); Latent for the cliff (any job over `REPL_ENTRY_DOCS` 256 items or over 4 MiB — every real bulk job once the extraction board lands; the 300-doc fixture is the largest tested). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) ("A shard that has items gets one entry per pack, at most `REPL_ENTRY_DOCS` … or `REPL_ENTRY_BYTES`"). Code: `commit_chunks`, `chunk_fits`, `finish_chunk`, `push_manifest`, `push_item` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::split_bytes`, `extract_statement`, `contains_param`, `byte_len` in [body.rs](../../../../crates/surrealastic/src/body.rs).

**Affects.** `Layout::write` latency for `project` (CPU on one runtime worker before the first entry is sent); job throughput per workspace.

**Flow.**

1. A job that fits one entry takes the fast path: 250 items in 0.04 s (E5). A job with 300 documents whose items are 20 KB each is over `REPL_ENTRY_BYTES`, so `commit_chunks` leaves that path and walks the items.
2. For every item it calls `chunk_fits(&carry, &trial)`, which runs `finish_chunk(prefix.clone(), &trial)`: `trial = batch.clone()`, the commit body is cloned, `push_item` re-runs for up to 256 items (an `accept_sql` scan and a `logged()` deep clone per item), `push_manifest` rebinds every item's `logged()` body again, and `byte_len` serialises every accumulated parameter. The cost of step `n` is proportional to the size of items 1..n.
3. With 256 items of 20 KB per chunk that is about 256 × 256 / 2 × 40 KB of cloning and serialisation per chunk, several GB of memory traffic for one job, all before the first entry is sent. Measured with ~1.5 KB Venus-shaped bodies: 500 items 7.9 s, 1 000 items 16.2 s, 2 000 items 31.8 s (E5) — a cliff past 256, then about 16 ms per item, growing with body size. A 10 000-doc first import spends minutes of CPU on the writer before the first entry is sent.
4. The commit body is cut by `Body::split_bytes`. For each statement `extract_statement` tests every parameter name against the statement (`contains_param`) and `byte_len` serialises the growing body again: quadratic in the number of statements, and `project` emits about twelve statements per document.
5. The step 6 "Entry limit" scenario passes because its 300 documents are a few bytes each.

**Fix.**

1. Size incrementally: `item_bytes(item)` already exists. Keep a running `bytes` per chunk (statement text plus `logged()` size, computed once per item and cached in `pack_items` too), compare with `max_bytes`, and build the `Body` (`finish_chunk`) once per chunk at the end; never clone the batch to test a fit.
2. In `split_bytes`, collect the parameter names each statement references in one `$name` token scan, then look those up in the map, instead of `contains_param` per key; size each piece from per-statement sizes computed once.
3. **Test:** pure test in `layout.rs` (E5 kept): `commit_chunks` on 4 000 Venus-shaped items returns in under 2 s with every chunk `byte_len() ≤ 4 MiB`, and `t(4000) < 3 × t(2000)`.

**Trade-offs.** None on correctness: the output chunks are the same. The 4 MiB bound stays approximate because `byte_len` ignores RPC framing.

**Merges:** scale-audit H5; scale-audit-v2 H6.

---

## M1. Degenerate map rows: `ack = 0` acks a write with nothing committed, `shard_count = 0` panics

**Severity:** Medium. **Role:** Security. **When:** Latent (operator SQL, a restored backup, `upsert_set` misuse, or the public `Cluster::upsert_set` / `upsert_layout`; Venus's own writers always write `ack ≥ 1`). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (`copies`, `ack`, `shard_count` have no stated bounds). Code: the DDL in [store.rs](../../../../crates/surrealastic/src/store.rs) (no `CHECK` constraints), `Writer::write` (`committed.len() >= ack as usize` with `ack = set.row.ack`), `Writer::refresh_policy` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::load_set`, `upsert_set`, `upsert_layout` in [store.rs](../../../../crates/surrealastic/src/store.rs); `read_set_need`, `shard_for` (`key.rem_euclid(shard_count as i64)`), `Layout::open`, `Layout::read`, `fan_out`, `place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** Ack correctness, set liveness, every keyed read, placement.

**Flow.**

1. `load_set` reads `ack: i32` with no range check and the DDL has no `CHECK` on `ack`, `copies`, or `shard_count`.
2. `ack = 0`: `committed.len() >= 0` after the first reply of any kind → `write` returns `Ok(1)` with no copy committed, `_repl:state` at 0, no log row, and the only copy `refused` (E8a); the job is marked done; the next write gaps on every copy. With `ack < 0` the cast wraps to a huge `usize` and every write waits forever (every lsn stays `occupied`).
3. `ack > copies`: the claim waits for a quorum that cannot answer ([H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)).
4. `shard_count = 0` or `shard_count_next = Some(0)`: `shard_for` panics "remainder with a divisor of zero" (E8b) in `fan_out` after the commit landed, in every `Layout::open`, and in every keyed router read, where the `JoinSet` swallows the panic as an empty result.
5. `copies = 0`: `place_set` removes every copy but the last and drops their databases.

**Fix.**

1. `load_set` / `upsert_set`: refuse `ack < 1 || ack > copies.max(1)`; `load_layout` / `upsert_layout`: refuse `shard_count < 1` (and `shard_count_next < 1` when set), naming the row. Validate in `set_graph_copies` too; make `shard_for` return an error; clamp in `write` (`ack.clamp(1, copies)`).
2. `CHECK (copies >= 1 AND ack >= 1 AND ack <= copies)`, `CHECK (shard_count >= 1 AND (shard_count_next IS NULL OR shard_count_next >= 1))`, and `CHECK (weight >= 0)` in the DDL.
3. **Test:** `UPDATE repl_set SET ack = 0`, write with `RejectBodyAlways` on every copy; assert `Err` (today `Ok`). `UPDATE layout_db SET shard_count = 0`; assert `Layout::open` returns `Err` (today a panic). E8 as a regression: `ack = 0` is refused at `upsert_set`; `shard_for(1, 0)` is `Err`.

**Trade-offs.** A set that ran with a bad row stops writing until the row is fixed; better than a false `Ok`. A restored backup with bad rows fails the migration loudly instead of misbehaving quietly.

**Merges:** scale-audit-skilled M1; scale-audit-v2 M8.

---

## M2. Operator strings reach SurrealQL as identifiers and HTTP as headers, and `LIKE` patterns as wildcards

**Severity:** Medium. **Kind:** Security / hardening. **When:** Latent (operator-controlled input — a mistake rather than an attack; a `⟩` or CR/LF in a map name). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (`namespace`, `database`, `node_id` text). Code: `guard::quote_ident` in [guard.rs](../../../../crates/surrealastic/src/guard.rs); `link::ensure` / `raw` / `query_json` / `script` in [link.rs](../../../../crates/surrealastic/src/link.rs); `http::Request::new` in [http.rs](../../../../crates/surrealastic/src/http.rs) (`surreal-ns: {namespace}\r\nsurreal-db: {database}` with the root Basic auth); `shard_database`, `ensure_wiki`, `wiki_layout` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs); `store::add_node`, `store::join_node` in [store.rs](../../../../crates/surrealastic/src/store.rs); `writer::built_database` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A workspace id from `VENUS_GRAPH_WORKSPACES` becomes the commit-set database name and, with `_{epoch}_{shard}`, every shard database name. A node id from `add_node` becomes part of every rebuilt database name (`{set}__{node}__f{fence}`).
2. `quote_ident` wraps a name that is not a bare identifier in `⟨…⟩`. That quoting has no escape for `⟩`, and the scripts are multi-statement, so a namespace of `search⟩; USE DB x; REMOVE TABLE victim; USE NS ⟨search` runs the `REMOVE TABLE` on the node and returns normally (E15); a workspace id of `a⟩; REMOVE DATABASE ⟨b` yields `DEFINE DATABASE ⟨a⟩; REMOVE DATABASE ⟨b_1_0⟩` on every node. The same applies to a node id inside `REMOVE DATABASE IF EXISTS ⟨…⟩` when a rebuild cleans old names.
3. `Request::new` puts `namespace` and `database` into headers unescaped: a name with CR/LF injects a header, or a body, into the export/import request. The same request carries the root Basic credentials, and a `SURREAL_USER` with a CR or LF injects a header line.
4. `wiki_layout` and `copy_pairs` count and list sets with `set_id LIKE '{db_id}%'`. `_` is a `LIKE` wildcard, and workspace ids contain `-` while tests contain `_`; a wiki's count can include another wiki's sets ([L4](#l4-the-dev-shape-is-seeded-into-every-deployment)).
5. None of these inputs is validated at `serve`, `ensure_wiki`, `add_node`, or `join_node`.

**Fix.**

1. Validate a workspace id as a UUID (the product already uses UUIDs; tests may keep a documented `[a-z0-9]+` form) and a node id as `[0-9]+` at the entry points, before any name is built.
2. `quote_ident` refuses `⟨ ⟩ \r \n \0` and control characters (fail closed). `Request::new` validates header values, and `Config::from_env` refuses a credential with control characters.
3. Use `starts_with(set_id, $1)` (or `left(...) = $1`) instead of `LIKE`, and escape `_` and `%` where `LIKE` stays.
4. **Test:** E15 as a regression: the name is refused and `victim` survives. A `SURREAL_USER` with a CR is refused at `Config::from_env`.

**Trade-offs.** None.

**Merges:** scale-audit M5 and the credential bullet of its M12; scale-audit-v2 L3.

---

## M3. The body rule is a denylist of four patterns

**Severity:** Medium. **Kind:** Security / hardening. **When:** Latent (no caller reaches the gaps today; every accepted statement is replayed onto every copy forever). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — guarded write](../scale.md#guarded-write) (the body rule; the invariant "same result when applied twice"). Code: `accept_sql`, `Body::statement`, `Body::define`, `create_without_id` in [body.rs](../../../../crates/surrealastic/src/body.rs).

**Flow.**

1. `accept_sql` refuses `rand::`, `time::now`, `+=`, `-=`, a `CREATE` without an id, and the keywords `commit`, `cancel`, `begin`. `Body::statement` accepts any other statement.
2. What passes: the session variables `$session`, `$auth`, `$token`, `$scope` (different on every connection, so a body using one gives different rows on each copy and on each replay); `SLEEP` (holds the guarded transaction and the connection gate); `SET n = n + 1` and `array::append(n, …)` (not idempotent, so a replay doubles the change); `RETURN`, which would end the guarded transaction before the log row; DDL and `REMOVE` through `statement`, which is meant for data.
3. `create_without_id` false-positives on the word "create" inside a string literal.
4. `Body::define` checks only the first word of each `;`-separated part, so `DEFINE TABLE x; REMOVE DATABASE y` is one "schema change".
5. Callers today are the layout's own statements and `project`, which are well formed. The rule is the only barrier between an owner's statement and every copy's disk, and it is a list of known-bad strings. The replay sink is [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist).

**Fix.**

1. Allowlist the first keyword of each statement in a data body: `UPSERT`, `UPDATE`, `DELETE`, `RELATE`, `INSERT` (with ids), `SELECT`, `LET`, `IF`, `FOR`, `RETURN`-free; refuse `$session`, `$auth`, `$token`, `$scope`, and `SLEEP` anywhere outside parameters.
2. `define` requires every part to start with `DEFINE` or `REMOVE`, and `REMOVE` to name a table, index, field, or event (never `DATABASE` or `NAMESPACE`).
3. **Test:** the `pure.rs` `body_rule` case extended with `SET n = n + 1`, `array::append(n, 1)`, `SLEEP 1s`, `RETURN`, and a literal containing the word "create".

**Trade-offs.** An owner that needs a statement form outside the list extends the list, in one place, with a test.

**Merges:** scale-audit M6; scale-audit-v2 L8 (the `accept_sql` bullet).

---

## M4. `rids` are deleted with no table allowlist

**Severity:** Medium. **Kind:** Security / poisoning. **When:** Live (needs a wrong `rids` from the owner or a manual edit of the commit set). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — the layout](../scale.md#the-layout) (`rids`: "the record ids or id ranges the body writes on a shard. They remove an item from a shard without a field scan"). Code: `shard_body`, `push_item` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `item_from` and `ItemPages::next`, which read `rids` back.

**Flow.**

1. `shard_body` writes `FOR $layout_rid IN array::union($layout_prev, $rids) { DELETE type::record($layout_rid); }` for a delete, and the complement of it for an update, inside the guarded transaction. `$layout_rid` is any string the item row carried; `Item.rids` is never validated in the crate.
2. `rids` is stored in `_layout_item`, `_layout_commit`, and `_layout_rids` on the commit set and read back on every refill and replay, so one wrong entry is replayed onto every shard copy for as long as the commit is in the queue.
3. An entry such as `_repl_log:12`, `_repl:state`, `_layout:cursor`, `_layout_rids:{another key}`, or `page:{another doc}` deletes a row outside the item: a log row, the layer's own state on the shard, another item's rid list (so that item can no longer shrink), or another document's page row.
4. A non-record string makes every copy refuse the shard entry, and the pump retries it every 200 ms ([M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)). `Layout::write` does not check `rids`; `project` builds them from `doc_id` and block ids, which are validated only by the panics of [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever).

**Fix.**

1. At `push_item` / `Layout::write`, refuse an item whose `rids` entry is not a record id (`Body`'s parser) or names a table starting with `_`. Apply the same check when `rids` is read back before a refill or a replay.

**Trade-offs.** None.

**Merges:** scale-audit M10; scale-audit-v2 L8 (the `rids` bullet).

---

## M5. Guard replies are recognised by substring in arbitrary server text

**Severity:** Medium. **Kind:** Robustness. **When:** Live, rare (needs a server error whose text contains a guard word: an owner `THROW` or `ASSERT` message, or an engine message that echoes a value or record id — E3). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — guarded write](../scale.md#guarded-write) (replies `ok`, `already`, `fenced`, `gap at N`, `divergent`). Code: `guard::classify` in [guard.rs](../../../../crates/surrealastic/src/guard.rs), applied to every statement error in `link::parse_reply` / `link::apply` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Writer::write` (`Reply::Fenced` → `stopped`) in [writer.rs](../../../../crates/surrealastic/src/writer.rs). The engine-error side of text classification is [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes).

**Affects.** The whole writer (every set in the process), catch-up starts, copy rebuilds.

**Flow.**

1. The guard throws plain words: `THROW "fenced"`, `"divergent"`, `"gap at N"`. `classify` looks for those words anywhere in the error text of any statement of the script.
2. SurrealDB's type errors echo the value: a Venus body fails a field type check on a value that contains the word `fenced` (a document whose `level` field received the text `divergent` is the same case); `classify` reads it as the guard's reply (E3a: `ApplyReply { status: Fenced }`).
3. `Writer::write` sets `stopped`; the entry rolls back at the tip with `Err("fenced")`; every later write on every set fails "writer stopped" (E3b, E3c); the renew loop exits within 3 s and the lease lapses — and the process never re-opens its layouts ([H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)). For `divergent`: `Reply::Out`, `note_out`, the copy `failed`, a snapshot from the reference, which refuses the same body and is rebuilt in turn; the job is re-run each second ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)).
4. The body-result variant of this concern was **disproved**: with the guard script's shape SurrealDB returns only `NONE` and the transaction's `RETURN` objects, so a stored `status: ok` never reaches `parse_reply` (E2).

**Fix.**

1. Throw unguessable markers from the guard (`__repl_fenced__`, `__repl_gap__ {n}`, `__repl_divergent__`, or a `surrealastic:` prefix) and match the whole message. Keep the old words as a fallback for one release if a rolling upgrade needs it.
2. Classify only errors raised before the first body statement; anything else is `Body`.
3. **Test:** E3a as a regression: a type error on the value `fenced` returns `Err`, and `writer.write(Body::statement("THROW \"fenced\""))` leaves the writer running and the copy `refused`.

**Trade-offs.** None.

**Merges:** scale-audit M11; scale-audit-v2 M5.

---

## M6. Bad inputs panic instead of failing the job, and a repeating job error is retried every second forever

**Severity:** Medium. **Kind:** Robustness. **When:** Live (the endless retry); Latent for the panic (the fixture block ids are `h1` and `h2`; the extractor comes with the next board: a `HeadingBlock.block_id` with `-`, `.`, or a space; duplicate block ids). **Status:** Open. [Back to summary](#issues)

**Where:** [plan.md step 6](./plan.md#6-step-project) ("A failure that would repeat (`key collision`, an invalid doc id) marks the row `failed`"; "Graph not acked"). Code: `record_id`, `ident`, `Body::upsert`, `Body::delete_range` in [body.rs](../../../../crates/surrealastic/src/body.rs); `quoted_bare`, `heading_id`, `mention_id`, `plain_id`, `heading_blocks` in [project.rs](../../../../crates/venus-graph/src/project.rs); `claim_job`, `release_pending`, `repeats`, `run_job` in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs); the loop in [main.rs](../../../../crates/venus-graph/src/main.rs).

**Affects.** Every workspace served by the process (the panic); the wiki's `graph_jobs` row and its later work (the retry).

**Flow.**

1. `Body::upsert(id)` calls `record_id`, which is an `assert!(is_record_id(id))`. `Body::delete_range` asserts on the table name. `quoted_bare` asserts that a record-id part is non-empty letters, digits, or `_` (an `assert!`, while `doc_id` gets the graceful "doc id must be" error).
2. The next board's extractor derives heading block ids from headings. A slug with a `-` (`# Getting-started` → `getting-started`) is the common case, and it is not accepted: a block id `h-2` panics at `quoted_bare` after the claim, and the row is left `pending` with `owner` set ([M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies)). `project` runs inside the `serve` loop (`run_job`); the `assert!` panics that task; `main` has no catch, so the process exits (E13). Every workspace served by that process loses its writer and its monitor until a supervisor restarts it, and the same document panics it again.
3. A job that fails on every attempt for a reason `repeats` does not know (it knows two messages): a body the schema refuses, a send that times out ([H2](#h2-one-oversized-document-wedges-a-wikis-writes)), a copy that keeps answering `gap`, or duplicate block ids — `Err("heading block id h2 repeats")` re-queues every time: three `run_job` calls, `attempts` 1, 2, 3, the row still `pending` (E13). `release_pending` sets the row back to `pending` with `attempts + 1`; nothing reads `attempts`.
4. `serve` claims the row again one second later. Each attempt re-sends the whole job to every copy; in `serve` that is one Postgres write and a full `project` build per second forever.
5. `graph_jobs` has one row per workspace, and a pending row coalesces the next flush into it, so the wiki's later work waits behind the failing job for as long as it fails.
6. `claim_job` also runs `ensure_graph_jobs` (`CREATE TABLE IF NOT EXISTS`) on every call: DDL once a second per workspace.

**Fix.**

1. Return errors (`anyhow::bail!("record id …")`, "block id …") from `Body` builders and from `project`; `run_job` already marks an error that will repeat as `failed` (`repeats`), so add "record id", "block id", and "heading block id … repeats" to it.
2. Decide the block-id alphabet once (`[A-Za-z0-9_-]`, with `-` allowed), and make `Body`'s record-id parser accept it inside array keys. Validate `block_id` like `doc_id`.
3. Cap `attempts` (for example 10); past the cap mark the row `failed` with `last_error`, which the next flush already turns back into `pending`. An operator can reset the row.
4. Run `ensure_graph_jobs` once in `serve`, not in `claim_job`.
5. **Test:** E13 as a regression: both docs (duplicate block ids; a block id `h-2`) end as a `failed` row with `owner` released and no panic. A job failing on an unknown message stops being claimed after the cap.

**Trade-offs.** A job that fails ten times waits for the next flush; an operator can reset the row. None for the rest.

**Merges:** scale-audit M4 and M7; scale-audit-v2 L4.

---

## M7. A shard entry every copy refuses blocks that shard's queue forever

**Severity:** Medium. **Role:** Architect. **When:** Latent (a shard body the search schema rejects on every copy: a field type or `ASSERT` added by `define_on`, or a rid `type::record` cannot parse). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — refused body](../scale.md#refused-body) ("Every copy refusing the same body is not a refusal. The body is bad: the caller receives the error"). Code: `apply_group`, `apply_in_order`, `drain_queue` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); the pump task in `Layout::open`; `Writer::write`'s `every_copy_rejected` branch.

**Flow.**

1. Commit c (acked on the graph) carries an item whose shard body fails on both copies; `apply_group` returns `Err`; the commit is queued.
2. Every 200 ms pump tick re-sends the same failing entry to both copies; later commits queue behind it; the shard's cursor stops; `lag()` grows; `min_commit` reads answer `behind` forever.
3. After 24 h `_layout_commit` passes the age limit and the shard is refilled from `_layout_item`; the refill writes the same item body through `run_body`, fails the same way, and never completes.
4. The design's rule cannot hold for shards (the caller hears only commit-set failures), and no state marks the shard or the item.

**Fix.**

1. In `apply_group`, classify an all-copies body rejection: park the commit in a per-shard dead-letter list, mark the set yellow with the reason in `repl_copy.reason`, and keep applying later commits. Back the pump off when it repeats.
2. The refill skips a parked item and records it.
3. **Test:** a shard schema with `DEFINE FIELD text ON heading TYPE string ASSERT $value != "x"` via `define_on`, then an item with text `"x"`; assert the pump stops re-sending within a few ticks and the condition is visible (today sends grow every 200 ms).

**Trade-offs.** See [D6](#d6-when-a-shard-body-is-refused-by-every-copy).

**Decision:** [D6](#d6-when-a-shard-body-is-refused-by-every-copy).

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) M3.

---

## M8. Repairs have no retry, and `refused_again` is never repaired or replaced

**Severity:** Medium. **Role:** Architect. **When:** Live for the first part (any transient failure during a repair); Latent for the dead state (a second refusal of the same entry after a rebuild). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — refused body](../scale.md#refused-body) step 4 ("The writer stops sending to it, and the monitor and placement handle it as a lost copy"). Code: `Mover::on_body_error`, `note_out`, `repair`, `finish`, `spawn_repair`, `queue_repairs`, `Mover::start`, `fill_in_background` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `probe_set`, `place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs). The first half extends [graph-copies M4](./graph-copies-review.md#m4-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed); the `refused_again` dead state is new.

**Flow.**

1. Copy Y refuses a body twice → `refused` → `repair` → `rebuild`; the snapshot export or `commit_source` fails because the reference misses the 400 ms `PROBE_DIAL`; the error is printed and Y stays `refused`. `probe_set`, `start`, and `fill_in_background` skip it until a process restart.
2. For `refused_again`: the claim's repair list matches only `failed{divergent}`, `failed{version}`, and `refused`; `place_set` sees an existing copy row on the wanted node and adds nothing. The copy is dead forever, although the design says placement handles it as lost (the monitor never writes copy state; placement never replaces a row that exists).

**Fix.**

1. Give repairs the backoff loop catch-up has (`fill_in_background`-style) while the writer holds the lease.
2. In `place_set`, treat a `failed{refused_again}` copy as absent after `REPL_REALLOCATE_DELAY_MS`: place a `joining` copy on the next ranked node, or rebuild in place.
3. Add `refused_again` to the claim's repair list once the copy's version matches an in-sync copy again.
4. **Test:** `RejectEntry` → `failed{refused_again}`; clear the fault; run probe and placement for `2 × REPL_REALLOCATE_DELAY_MS`; assert the copy leaves `failed`. `hold_state` on the reference during a repair, release it; assert the repair is retried.

**Trade-offs.** Retrying a `refused_again` copy costs repeated rebuilds on a node that may be broken; the delay bounds that to one attempt per interval.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) M4.

---

## M9. A catch-up refusal never enters the refused repair ladder

**Severity:** Medium. **Role:** Architect. **When:** Latent (a copy that missed the live write and deterministically rejects the replayed entry: schema drift while down, an engine difference mid rolling upgrade). **Status:** Open. [Back to summary](#issues)

**Where:** [Refused body](../scale.md#refused-body): "A copy is `refused` when its transaction failed on a body that another copy committed from the same `prev`" — a replayed entry is such a body. Code: `LaneCopy::catch_up` (`job.rejected += 1; bail!("catch-up refused at lsn …")`) and `Mover::finish` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** The copy, and a claim that needs it for `ack`.

**Flow.**

1. Copy C is down when entry N lands; it returns and the probe starts catch-up.
2. The replay of N fails with a body error → "catch-up refused" → `lagging` with backoff (≤ 60 s) → the same replay forever; C never becomes `refused`, so version, `ensure`, the one resend and the rebuild never run.
3. If C is needed for `ack`, every later claim fails at `load_set` with the same error: the workspace is unclaimable until C is repaired by hand.

**Fix.** On the second refusal of the same lsn on replay, run `on_body_error`'s ladder (version → `ensure` + one resend → rebuild or refill). **Test:** live (`fault`): pause B, write N, redefine a field on B with a breaking `ASSERT`, resume B; assert B ends `refused` then repaired, not perpetually `lagging` with `rejected_replays()` climbing.

**Trade-offs.** A copy that rejects one replay for a transient reason is still not refused (the second rejection is required).

**Source:** [scale-audit-v2](./scale-audit-v2.md) M6.

---

## M10. `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down

**Severity:** Medium. **Role:** Architect. **When:** Latent (a commit copy that misses the 400 ms maintenance bound at open, a `wait_through` 10 s miss, or any `refill_one` error during open). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — failure detection](../scale.md#failure-detection) (Red search: "the graph still answers links and `norm`"). Code: `Layout::open` → `rebuild_queue` (`?` on `commit_source`, `wait_through`, `read_commits`, `refill_trimmed`), `commit_source`, `refill_trimmed` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `serve` in [project.rs](../../../../crates/venus-graph/src/project.rs).

**Flow.**

1. The claim succeeds with copies A and B.
2. `rebuild_queue` → `commit_source`: each in-sync copy gets 400 ms to dial and 400 ms for the state read; A's socket gate is busy, so none answers; `?` fails `Layout::open`; `serve` returns `Err` and the process exits, the lease released only by expiry.
3. Or `trimmed_behind` → `refill_trimmed` → `refill_one` fails; same outcome. A search problem stopped the graph's writer.

**Fix.**

1. Make `rebuild_queue` best effort: on any shard-side error leave the queue empty (or from the remembered cursor) and let the pump and probe retry with backoff; only commit-set claim errors may fail `open`.
2. Give `commit_source` at open the same wait `wait_through` has, instead of one 400 ms pass.
3. **Test:** `hold_state` on the commit set's in-sync copy between the claim and `rebuild_queue`; assert `Layout::open` returns `Ok` and the queue is rebuilt once the copy answers.

**Trade-offs.** An open that returns with an unbuilt queue reports `lag()` as unknown for the first seconds, which is already the case while a shard copy is down.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) M7.

---

## M11. Copy-state writes are not lease-guarded and a fenced layout keeps writing

**Severity:** Medium. **Role:** Cross-role. **When:** Live in the window between a lease moving and the old writer's next renew tick (a GC pause, a partition to Postgres but not to SurrealDB). **Status:** Open. [Back to summary](#issues)

**Where:** [Failure detection](../scale.md#failure-detection): "Copy state is written by that wiki's writer"; Roles: a writer never writes without the lease. Code: `store::set_copy_state`, `store::fail_copy` (plain `UPDATE`s) in [store.rs](../../../../crates/surrealastic/src/store.rs), unlike `set_copy_position`, `set_node_state` and `switch_copy_databases`; writers `mark_lagging`, `promote_at_head`, `finish`, `fail_at` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); the layout's probe and placement tasks in [layout.rs](../../../../crates/surrealastic/src/layout.rs) never consult `Writer::is_stopped`.

**Affects.** `repl_copy.state` as the router reads it; placement rows.

**Flow.**

1. The new writer claims and promotes copies to `in_sync` in Postgres.
2. The old writer's outstanding entry answers `fenced` (`stopped = true`) while another late reply is a `gap` → `mark_lagging` writes `lagging`; its probe keeps calling `force_lagging` on copies it still believes lag (E14: after the lease moved, the old writer's `force_lagging` set the row to `lagging`).
3. The new writer's memory says `in_sync`, so it never rewrites the row; the router excludes the copy until a writer restart.

**Fix.** Add the `repl_lease` predicate (`holder`, `fence`, `lease_until > now()`) to `set_copy_state`, `fail_copy` and `set_copy_position`, threading `(lease, holder, fence)` from the writer; make the layout's pump, probe, sweep, placement and watch tasks exit when `writer.is_stopped()` (and [H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor) drops the layout). **Test:** E14 as a regression: after the lease moves, `force_lagging` from the old writer leaves `repl_copy.state` at `in_sync`.

**Trade-offs.** One join per state change; a stale writer's in-memory state no longer reaches Postgres, which is the intent.

**Source:** [scale-audit-v2](./scale-audit-v2.md) M3.

---

## M12. A `graph_jobs` row is stranded when its claimant dies

**Severity:** Medium. **Role:** Architect. **When:** Live (`serve` or a job runner killed or panicked between `claim_job` and `record_sha` / `release_pending` / `mark_failed`). **Status:** Open. [Back to summary](#issues)

**Where:** [step 7](./plan.md#7-step-enqueue) ("One writer claims the row") and [step 6, Graph not acked](./plan.md#6-step-project) (only a clean failure releases the claim). Code: `claim_job` (`state = 'pending' AND (g.owner IS NULL OR g.owner = $2)`) in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs); the sidecar's `enqueue_graph_job` keeps `owner` for a pending row in [queue.rs](../../../../crates/venus-sidecar/src/queue.rs); `holder_name` gives every process start a new name.

**Affects.** The wiki's `graph_jobs` row: projection stops updating for that wiki.

**Flow.**

1. `claim_job` sets `owner = H1`. The process dies.
2. The restarted process has a new holder name: `claim_job` returns `None` every second and nothing is logged (E7: after the lease moved, `None`; after a flush, `None`; row `pending`, owner `holder-a`).
3. The sidecar's next flush coalesces into the pending row and keeps `owner`. Only `lost` → `requeue` or manual SQL clears it. [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)'s panic reaches this on every restart with a fixed `VENUS_GRAPH_HOLDER`.

**Fix.** Reclaim a stale claim in the same CTE: `(g.owner IS NULL OR g.owner = $2 OR NOT EXISTS (SELECT 1 FROM repl_lease l WHERE l.holder = g.owner AND l.lease_until > now()))`, or age on `claimed_at`. **Test:** E7 as a regression (Postgres-only): claim as A, move the lease to B, `claim_job(…, B)` returns `Some`.

**Trade-offs.** None; the lease row is already the authority in the claim.

**Source:** [scale-audit-v2](./scale-audit-v2.md) M4.

---

## M13. The shard backlog is unbounded in memory, loaded whole at takeover, and drained inline on the write path

**Severity:** Medium. **Kind:** Performance / Memory. **When:** Live (the in-memory queue during a search outage; the drain after any shard outage; `trimmed_behind` on every drain once the commit set was ever trimmed); Latent (a shard far behind: a long outage, an epoch flip, or a trimmed commit set; a backlog of 10 000 queued commits). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — shard cursor](../scale.md#shard-cursor) (takeover: "reads each shard's cursor and applies `_layout_commit` from the next lsn through the commit head"), [scale.md — write path](../scale.md#write-path) step 4 ("The queue is the writer's memory"; "the write path reads only memory: no dial, no reconnect, no Postgres read"; "the write drains that shard's queue first"). Code: `Inner::apply_in_order` → `drain_queue` → `trimmed_behind` → `refill_trimmed`, `Pending { items }`, `Inner::queue`, `rebuild_queue`, `read_fill`, `read_commits`, `replay_tail` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** The writer's memory; job latency; restart time.

**Flow.**

1. Both copies of a shard are down. Each commit acks on the commit set; `fan_out` finds no `in_sync` copy and pushes the commit's items for that shard onto `queue[shard]` as a `Pending` holding every item body. Nothing bounds that list while the shard is away, and the commit set keeps accepting: 300 jobs queue 300 `Pending`s; an outage of a few hours on an active wiki holds every commit's projection in the writer's memory. A restart loses nothing (`_layout_commit` rebuilds the queue), so the durable design holds; only the running writer's memory is unbounded.
2. The nodes return. The next `Layout::write` commits, then `apply_in_order` drains all 300 serially before its own commit (3–6 s; 10 000 queued commits → minutes) while the pump can only `try_lock`.
3. If the commit set was ever trimmed (`commit_trimmed > 0`: every scratch test and step 14's `serve`), every `drain_queue` — even with an empty queue — first runs `trimmed_behind`: two Postgres reads, a blocking TCP probe per copy, and a maintenance read, and a full inline refill when the cursor is behind. `refill_trimmed` from the probe tick has no backoff: a build that keeps failing restarts every second, re-reading the item table and rewriting the shard each time.
4. At a takeover, `rebuild_queue` reads every commit after a shard's cursor with `read_commits`, which pages the reads but returns one `BTreeMap` holding all of them, each with its items' bodies. The queue then holds all of them too, as `Pending` with `items: Vec<Item>`. A shard 200 000 commits behind with 10 KB per commit holds 2 GB twice. `read_fill` does the same for the tail after `L0`, as a `Vec<Body>`, and `replay_tail` reads it again, replaying serially inside `Layout::open` before the first body is written.
5. The durable side is bounded (`_layout_commit` keeps what the lowest cursor needs, on shard sets), so the fixes are on the reader and the queue.

**Fix.**

1. Bound the queue by bytes (the same `REPL_LOG_RETAIN` limits the durable queue has): past the bound, drop the queued items for that shard, record the shard as "needs refill", and let the pump refill it from `_layout_item` when a copy returns, exactly as a trimmed cursor does today (`trimmed_behind`).
2. Drain at most N commits or T ms, then queue the new commit and let the pump continue (order is kept). Move `trimmed_behind` to the probe and have `drain_queue` trust a flag; `back_off` for `refill_trimmed`.
3. Page the backlog: read and apply `REPL_CATCHUP_BATCH` commits (bounded by bytes, as in [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)) before reading the next page; keep in the queue only the commits read but not yet applied. Keep `(commit, fence)` in `Pending` and read bodies from `_layout_commit` at apply time.
4. `read_fill` writes each tail page as it is read.
5. **Test:** stop both search nodes, write 300 commits touching one shard, start them, time one more 1-doc `write` (under 1 s); a trimmed commit set with a shard whose `run_body` fails every time → `cluster.refills()` stays at 1 over 5 s. An outage longer than the byte bound ends with the shard marked for refill and the writer's queue under the bound.

**Trade-offs.** A long outage ends in one refill instead of a replay, which is what a long outage already costs on disk. A takeover behind a large backlog makes progress in pages instead of after one long read. A later commit may land a pump tick later instead of inside the call, which the design already allows as queued apply.

**Merges:** scale-audit M8 and M9; scale-audit-v2 M10.

---

## M14. The guarded-write reply echoes every row, and every entry is validated, serialised, and echoed several times per send

**Severity:** Medium. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#issues)

**Where:** Code: `link::apply`, `parse_reply`, `reply_from_text`, `status_word`, `query_json` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Body::upsert`, `insert_relation`, `statement`, `logged` in [body.rs](../../../../crates/surrealastic/src/body.rs); `Writer::write` (`accept_sql(body.sql())`), `LaneCopy::send`, `Mover::settle_short` in [writer.rs](../../../../crates/surrealastic/src/writer.rs). The result-set side is [L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send).

**Affects.** The writer's runtime threads and network, for every graph and shard copy of every entry.

**Flow.**

1. The builder emits `UPSERT … CONTENT $p` and `RELATE … CONTENT $p` with no `RETURN` clause; SurrealDB 2.x returns the written record for each, so one guarded write's response carries every row the body wrote, with their bodies: two to three times the request's parameter bytes.
2. `parse_reply` takes each result as a `surrealdb::Value` and calls `value.to_string()` on it (Display text, a fresh `String` the size of the row) only to compare with `"NONE"`.
3. For every non-`NONE` result `status_word` lowercases the whole text (a second full copy) before `find("status")`.
4. At the 4 MiB entry cap that is about 10 MB of reply and 30 MB of string churn per copy per write, on the writer's runtime threads, for every graph and shard copy that received the entry.
5. Request side: `Writer::write` calls `accept_sql(body.sql())` and `link::apply` calls it again on the same entry (each a `to_ascii_lowercase` of up to 4 MiB, and eight scans of the text); `apply` then binds the parameters once for execution and again inside `logbody` (`Body::logged()`, a deep clone per copy — about 50 MB of traffic per 4 MiB entry), so the wire message carries every parameter twice.
6. `settle_short` and the catch-up replay repeat all of this per resend.

**Fix.**

1. Append `RETURN NONE` in the builder (`Body::upsert`, `insert_relation`, and `statement` for writes), after confirming on 2.7.0 that it is accepted after `CONTENT` and that the per-statement result is then `NONE` (E2 showed that inside the guarded transaction SurrealDB returns only `NONE` and the transaction's `RETURN` objects, so what remains to confirm is the builder's own output, not the guard).
2. In `parse_reply` and `query_json`, test `matches!(value, surrealdb::Value::None)` before formatting, skip array results outright, and convert by value.
3. In `status_word`, find `"status"` case-sensitively (the reply text comes from our own script).
4. Build the script and the logged body once per `Arc<Entry>`: cache `sql()` and `logged()` on `Body` (or on `Entry`), check the rule once at `Writer::write`, and let the server derive the log row's `body` from the bound parameters in the script.
5. **Test:** a unit test that `Body::upsert(...).sql()` ends with `RETURN NONE;` and passes `accept_sql`; a live comparison of the response length with and without it; a counter that `accept_sql` runs once per entry.

**Trade-offs.** Nothing is lost: the body rule already requires explicit ids, so no generated ids need to come back.

**Merges:** scale-audit-skilled M5; scale-audit L6; scale-audit-v2 L8 (the `apply` bullet).

---

## M15. The position sweep fires `NOTIFY repl_map` for every moved copy; every process reloads the whole map

**Severity:** Medium. **Role:** Performance. **When:** Live (any busy writer with the default `REPL_SWEEP_MS`; this is the steady-state trigger behind [third-node H1](./third-node-issues.md#h1-place_all-storms-postgres-on-every-notify-repl_map-and-stalls-on-serial-drops), which needs a failure). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) ("Postgres is written only when a copy changes state"). Code: `Writer::sweep_positions_except` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::set_copy_state`, `store::set_copy_position`, and the statement-level triggers in [store.rs](../../../../crates/surrealastic/src/store.rs); `run_map_watch` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); `spawn_reload`, `refresh`, `load_map` in [router.rs](../../../../crates/surrealastic/src/router.rs); `apply_nodes`, `place_all` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** Postgres, every process's router, and every layout in the process, on a busy cluster.

**Flow.**

1. Every `REPL_SWEEP_MS` the sweep stores each moved copy's position with `set_copy_position`; `repl_copy_notify` is `AFTER UPDATE … FOR EACH STATEMENT` with no row filter, so each position write — and a 0-row `set_copy_state` — sends `NOTIFY repl_map`, although `applied_lsn` is a cache.
2. The process's listener re-reads `repl_node`; the router runs `load_map`: three queries over the whole `repl_set`, `repl_copy`, and `layout_db`, then rebuilds the map; every layout runs `place_all` (third-node H1), three Postgres reads per set. `apply_nodes` also kicks placement on every node snapshot: every second while any node is down.
3. A 64-shard layout at a few writes per second moves about 130 copies per sweep: 130 notices per 30 s per layout, each costing several queries somewhere in the process, for a map that did not change in any way these readers use.
4. The notices share the default `PgPool` (sqlx default 10 connections) with `renew_lease`; a burst can hold every connection, and a renew that waits past the 10 s lease stops the writer.

**Fix.**

1. Make the `repl_*` triggers row-level with `WHEN (OLD.state IS DISTINCT FROM NEW.state OR OLD.database IS DISTINCT FROM NEW.database OR OLD.reason IS DISTINCT FROM NEW.reason)` (analogous conditions on the other tables), so position writes and 0-row updates never notify.
2. Debounce in `run_map_watch` (drain for 200 ms, read once); let `refresh` skip when the snapshot fingerprint (`store::copy_fingerprint`) is unchanged; kick placement on a node *change*, not on every snapshot.
3. Size the pool (`PgPoolOptions`: `acquire_timeout` under a third of the lease, enough connections for a reload burst) or give leases their own small pool.
4. Batch the sweep's writes into one `UPDATE … FROM unnest(...)` per set.
5. **Test:** monitor harness with `sweep = 1 s`: write 20 entries, sleep 3 s, assert `cluster.node_loads()` stays under 10 (today it grows by at least the moved copies per sweep).

**Trade-offs.** Row-level triggers fire per changed row (state changes are rare); the debounce adds up to 200 ms to map propagation, inside the 30 s tolerance.

**Merges:** scale-audit-skilled M6; scale-audit-v2 L7 (the trigger and placement bullets).

---

## M16. Reads after a database switch fail as statement errors instead of failing over

**Severity:** Medium. **Role:** Architect. **When:** Latent (a read that picks the switched copy during the map-reload window: tens of ms normally, up to `REPL_MAP_RELOAD_MS` while the listener reconnects). **Status:** Open. [Back to summary](#issues)

**Where:** Code: `LaneCopy::snapshot` and `switch_built` (the previous database is dropped right after the switch) in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and [layout.rs](../../../../crates/surrealastic/src/layout.rs); `fail_kind`, `read_set`, `spawn_reload` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Flow.**

1. Copy Y switches from `ws_1_0` to `ws_1_0__1__f7`; the old database is removed in the same call.
2. A router's `MapSnap` still names `ws_1_0`.
3. A read picks Y: "The database 'ws_1_0' does not exist" → `fail_kind` = `Statement` → returned to the caller; for `@@` the shard fails with that text instead of failing over.

**Fix.**

1. Classify "database does not exist" as a link-kind failure in `fail_kind` (eject the copy, fail over).
2. Delay dropping the previous database by one `map_reload` interval.
3. **Test:** rebuild a copy with `router.freeze_map(true)`; `read_set` must return `Ok` from the other copy.

**Trade-offs.** Old databases live 30 s longer per rebuild.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) M9.

---

## M17. Every write costs every shard a transaction, cursor-only for shards without items

**Severity:** Medium. **Role:** Performance. **When:** Latent (`shard_count ≥ 8`; 64 shards means 128 transactions and 128 log rows per write, twice during a split). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) step 3 ("Every shard gets an entry for that commit, including a shard with no items"). Code: `Inner::fan_out`, `apply_in_order`, `apply_group`, `shard_body` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `fan_out` spawns `apply_in_order` for every shard, including those whose group is empty.
2. `apply_group` packs `[]` into one `shard_body(&[], commit, fence, true)` (an `UPSERT _layout:cursor`) and sends it through `Writer::write`: a full guarded transaction per copy and a `_repl_log` row per copy.
3. Latency is parallel, but server work is not: 64 entries × 2 copies per write, each with the `Writer::write` bookkeeping, and each shard's log grows by a row per write regardless of items (which feeds the retention scan of H11).

**Fix.**

1. Advance a shard's cursor only when it has items, or piggyback: keep a per-shard "cursor due" and send the cursor-only entry at most every N commits; `lag` and `cached_lag` treat a shard with no pending items as at head.
2. For `min_commit` reads, pass the set of shards that received items in `(cursor, min_commit]` (known from `_layout_commit`) and treat the others as caught up.
3. **Test:** `shard_count = 8`, one `layout.write` with one item: `cluster.sends()` is `8 × copies + commit copies` today; after, at most `2 × copies + commit copies`; `read(…, Some(commit))` lists no untouched shard as `behind`.

**Trade-offs.** Changes when a shard's cursor moves, which the design treats as the projection clock; `behind` for `min_commit` becomes conditional on pending items. This is a design change and should be raised with the split step (plan step 15), which is where shard count first grows.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) M10.

---

## M18. The snapshot transport trusts its temp file, a truncated transfer, and an unbounded peer

**Severity:** Medium. **Kind:** Scale / Security. **When:** Live (the temp file); Latent for the rest (a shared host for the temp file; the source node or a proxy closing the TCP connection mid-export; a truncated transfer under TLS; a black-holed or trickling source). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — snapshot](../scale.md#snapshot) steps 2–5. Code: `Request::exchange`, `Request::recv_dump`, `Request::send`, `read_head`, `http::export`, `http::import`, `import_failed`, `http::dump_path`, `IO_TIMEOUT` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Affects.** Every snapshot and refill build; the writer host's disk and RAM; the build slot and the copy lock.

**Flow.**

1. A snapshot exports the reference database as SurrealQL text. `recv_dump` streams it to `std::env::temp_dir()/surrealastic-{pid}-{n}.surql` (`/tmp/surrealastic-{pid}-{n}.surql`, created by `File::create`: symlinks followed, umask permissions), then `import` posts the file and deletes it. It is re-opened for import after an arbitrary gap (an `Empty` stop, `report_lost`).
2. The writer host needs free space equal to the largest database it ever rebuilds from, at the temp directory, which in a container is often a tmpfs: that is RAM. A 10 GB graph on a writer with a 1 GB limit is killed by its own export. `recv_dump` streams to disk with no cap.
3. The name is predictable. `File::create` follows a symbolic link, so a local user who pre-creates `surrealastic-{pid}-1.surql` as a link to a file the writer's account can write makes the writer overwrite that file with the dump; on a shared host another local user reads the whole export, or swaps the file so attacker SurrealQL is imported as root into the copy.
4. `GET /export` is HTTP/1.0 close-delimited; the source dies mid-body, the connection gets a FIN, `io::copy` returns `Ok` (`exchange` tolerates `UnexpectedEof`), and `recv_dump` returns the partial file with status 200. `import_failed` accepts any body that is neither a JSON array nor contains `"status":"ERR"` (E10: two truncated bodies → `false`). A truncated import under TLS passes as success.
5. The import succeeds (a valid SurrealQL prefix); `_repl:state` is set to `L0`; catch-up replays `L0 + 1`. The copy claims `(L0, fence)` but lacks the rows from the tail of the export. Takeover's checks pass; only `verify_rows` could notice, and ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)) it may not run, so the copy is switched in with missing rows until the 30 s row check rebuilds it.
6. `TcpStream::connect` has no connect timeout and `IO_TIMEOUT` (120 s) is a per-read timeout only, so a peer that trickles one byte per 119 s, or a black-holed source, holds the copy lock, a build slot, and a blocking thread without end. There is no snapshot deadline.

**Fix.**

1. Create the dump with `O_EXCL` (`OpenOptions::create_new`, or `tempfile::NamedTempFile`, already a dev-dependency) and mode 0600 in a private directory, and import from the open handle. Or stream the export into the import without a file (pipe the response body into the request body once `L0` and `report_lost` have been read; `report_lost` reads the copy's own log, not the dump), or spool to a directory the operator configures (`REPL_SPOOL_DIR`) on disk with a free-space check and a size cap (`REPL_MAX_DUMP_BYTES`).
2. Verify the import before the switch: check `Content-Length` when present and treat a short body as failure; require a sentinel line at the end of the export, or compare per-table `count()` on the source at `L0` versus the built database (the export is not a snapshot, so the count must be taken as of `L0` or compared after catch-up).
3. A connect timeout and an overall `SNAPSHOT_DEADLINE` around export and import.
4. **Test:** a `TcpListener` that sends half of the body then closes; assert `export` errors (today `Ok`). E10 as a regression (`import_failed` on a truncated array is `true`); a unit test with a local TLS listener that closes mid-body fails the import (E18, blocked on TLS infra). The dump file is created with mode 0600 in a private directory.

**Trade-offs.** Streaming removes the retry-for-free of a spooled dump; a failed import is repeated with a new export, which is what a rebuild already does. One read per table on the source per rebuild.

**Merges:** scale-audit M1; scale-audit-skilled M8 and the snapshot-deadline bullet of its L1; scale-audit-v2 M11.

---

## M19. Reader inputs have no size limits

**Severity:** Medium. **Kind:** Security / DoS. **When:** Latent (needs a caller that forwards user text; the API is library-only today). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — read path](../scale.md#read-path). Code: `search`, `search_sql`, `exact`, `hydrate`, and `literal` in [query.rs](../../../../crates/venus-graph/src/query.rs); `guarded` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Flow.**

1. `search(router, layout, ws, words, k, offset, …)` builds `LIMIT {k + offset}`. Nothing caps `k`, `offset`, or `words.len()`; `saturating_add` makes `k = u32::MAX` a `LIMIT 4294967295`.
2. `literal` refuses `'`, `\`, and `;`, which keeps the text inside its string literal, but a megabyte of text is still a megabyte term for the analyzer on every shard, on a node capped at 1 GB.
3. `hydrate` then builds `FROM id1, id2, …` with every returned id, so the graph read scales with the same unbounded `k + offset`.
4. `exact` passes `norm` the same way (bounded to 20 rows, unbounded text), and `project` accepts a `doc_id` of any length (letters and digits only), which becomes part of every record id and of the item key.

**Fix.**

1. Cap `k` (for example 100), `offset` (for example 1 000), `words` and `norm` length (for example 512 bytes), and `doc_id` (for example 256 bytes); return an error past the cap.
2. Cap the hydrate batch to the hits actually returned after `skip(offset).take(k)`, which it already is, and assert it.

**Trade-offs.** A caller that needs more than the cap pages with `offset`.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) M2.

---

## M20. Every connection signs in as SurrealDB root, and reads are not proved read-only

**Severity:** Medium. **Kind:** Security. **When:** Live. **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — protocol](../scale.md#protocol), [scale.md — roles](../scale.md#roles). Code: `link::dial` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Router::read_set`, `read_layout`, `spawn_query` in [router.rs](../../../../crates/surrealastic/src/router.rs); `accept_read` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `link::dial` signs every WebSocket in as `Root` with `SURREAL_USER`/`SURREAL_PASS`: the lanes, the router's reads, the monitor's probe, and the maintenance connections all have full rights, DDL and `REMOVE DATABASE` included.
2. `Router::read_set` / `read_layout` execute whatever `query` they are given; only `Layout::read` calls `accept_read`, so a router-only process can write to copies, against the roles table. `accept_read` checks for a leading `SELECT` and no `;`. A `SELECT` whose `FROM` or `WHERE` wraps a write subquery with `RETURN` passes it, so it does not prove the statement is read-only either.
3. There is no injection path from a caller today (`literal`, `accepted_rid`, and the alnum `doc_id` rule hold). The exposure is the absence of a second line: any future caller mistake on the read path is root.
4. Also public in release builds: `testing_copy_urls`, `testing_node_url`, `freeze_map`, `raw`, and `apply` — a caller can redirect reads and the root signin to any URL ([L9](#l9-small-hardening-gaps)).

**Fix.**

1. Define a SurrealDB user per namespace with the `Viewer` role (read-only) in `schema(set)`, and sign the router's and the monitor's connections in as that user (`SURREAL_READER_USER`/`SURREAL_READER_PASS`).
2. Have `Router::read_set` call `accept_read`, and make `accept_read` refuse the write keywords (`UPDATE`, `DELETE`, `CREATE`, `INSERT`, `UPSERT`, `RELATE`, `DEFINE`, `REMOVE`, `LET`, `SLEEP`) anywhere outside string literals, as a cheap first filter under the role.
3. **Test:** a router read whose statement is an `UPDATE` is refused before it is sent; a `SELECT` with a write subquery is refused.

**Trade-offs.** One more credential pair in the environment and one more user per database.

**Merges:** scale-audit M3; scale-audit-v2 L8 (the router `accept_read` bullet).

---

## M21. The HTTP client reads responses whole and has no response size cap

**Severity:** Medium. **Kind:** Security / OOM. **When:** Latent (a misbehaving or compromised node). **Status:** Open. [Back to summary](#issues)

**Where:** Code: `Request::send`, `Request::exchange`, `read_head`, `Request::new`, `import` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. `send` copies the whole response body into a `Vec<u8>` with no cap: the `/import` response (one status line per statement of the dump, so millions for a large database) and `/version`. `import` then buffers it three times (`Vec<u8>`, `String`, `Value`).
2. `recv_dump` streams to disk with no cap ([M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)).
3. `Request::new` splits the authority on the last `:`. An IPv6 literal (`[::1]:8000`) keeps its brackets, which `TcpStream::connect((&str, port))` does not resolve, and `ServerName::try_from` rejects; TLS and HTTP paths fail on such a URL while the WebSocket path may not.
4. The Basic credentials go into the header unescaped; a `SURREAL_USER` with a CR or LF injects a header line ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)).

**Fix.**

1. Cap a response body at a few MB and the dump at `REPL_MAX_DUMP_BYTES`; fail past them. Stream the import response line by line instead of buffering it three times.
2. Parse the authority with `SocketAddr` for bracketed IPv6, else host and port.
3. **Test:** a fake node that answers `/version` with a 100 MB body is refused past the cap; `Request::new("https://[::1]:8000")` resolves.

**Trade-offs.** None.

**Merges:** scale-audit M12; scale-audit-v2 L8 (the `import` bullet).

---

## L1. Default root credentials and plaintext transport

**Severity:** Low. **Kind:** Security. **When:** Latent (dev publishes on loopback only). **Status:** Open. [Back to summary](#issues)

`Config::from_env` defaults `SURREAL_USER`/`SURREAL_PASS` to `venus`/`venus`, and Compose does the same (`${SURREAL_PASS:-venus}`). Every node is a full SurrealDB server with root access on that credential, and the WebSocket and HTTP paths are plaintext unless the URL says `wss`/`https`.

**Fix.** Refuse to start when the credentials are the defaults and any node URL is not loopback; require `wss`/`https` for a non-loopback node (the design already says so; the code does not check).

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L1.

---

## L2. Numeric environment values wrap silently, and configuration knobs accept zero

**Severity:** Low. **Kind:** Robustness. **When:** Latent (misconfiguration). **Status:** Open. [Back to summary](#issues)

**Where:** [scale.md — defaults](../scale.md#defaults). Code: `env_u64` and the `as u32` casts in [config.rs](../../../../crates/surrealastic/src/config.rs); `Writer::write`'s lease check, which compares the local clock with Postgres `lease_until`.

**Flow.** `env_u64("REPL_ENTRY_DOCS", 256) as u32` wraps: `4294967297` becomes `1`, and `REPL_ENTRY_DOCS=4294967296` becomes `0`. The same cast serves `REPL_ENTRY_BYTES`, `REPL_CATCHUP_BATCH`, and `REPL_MAX_BUILDS_PER_NODE`; `graph_copies` is `as u32` too. `REPL_RENEW_MS=0` → a renew per tick in a hot loop; `REPL_PROBE_MS=0` → probe and placement hot loops; `REPL_LEASE_MS=0` → always "lease expired"; `REPL_LOG_RETAIN=0` → the tip row is deleted each run. A host clock more than one lease ahead of Postgres refuses every write while Postgres still shows the lease held.

**Fix.** Per-knob minimums in `Config::from_env`; `u32::try_from(…)` with an error (or the default) on overflow instead of `as`, and a range check per value; log the effective values once; compare against Postgres's clock (`now()` returned by `claim_lease`). **Test:** unit test on `Config` with every knob at 0 and at `u64::MAX`.

**Merges:** scale-audit L2; scale-audit-v2 L5.

---

## L3. `serve` handles only Ctrl-C

**Severity:** Low. **Kind:** Robustness. **When:** Live. **Status:** Open. [Back to summary](#issues)

`main` selects on `ctrl_c()`. A supervisor's SIGTERM ends the process without `Monitor::shutdown` (which releases the monitor lease at once) and without dropping the layouts; the stand-by process waits one lease (10 s) instead of taking over at once.

**Fix.** Select on `SIGTERM` as well and run the same shutdown path.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L4.

---

## L4. The dev shape is seeded into every deployment

**Severity:** Low. **Role:** Architect. **When:** Latent (production node ids or hosts differ from `0,1,2,4,5` at loopback). **Status:** Open. [Back to summary](#issues)

**Where:** [Shape](./plan.md#shape) ("In dev, `node_id` is the port minus 28730"); [Replacement and join](../scale.md#replacement-and-join) (ids from `repl_node_seq`). Code: `migrate_allocation` → `seed_nodes` on every `serve`, `ensure_wiki_pool` → `members()` from the `NODES` constant rather than `repl_node`, the fixture wiki seeded whenever nothing was carried, `LIKE` with unescaped `%`/`_` in `wiki_layout`/`copy_pairs`, and a non-UUID workspace that makes `claim_job`'s `$3::uuid` error every second — all in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs).

**Flow.** Every `serve` start inserts loopback nodes `0,1,2` (and `4,5` under `GRAPH_COPIES > 1`, colliding with real ids) as `up`; a new wiki's copies are homed on them until placement moves them; the monitor probes phantoms and marks them `down`; `pool_health` is red meanwhile.

**Fix.** Seed only under an explicit dev flag or when `repl_node` is empty; read members from `repl_node`; seed the fixture wiki only in tests; `left(set_id, length($1)) = $1` for the prefix matches; validate workspace ids as UUIDs at start-up. **Test:** Postgres-only: `migrate_allocation` twice with a pre-existing `repl_node` set `{"3"}` inserts no `0` row.

**Source:** [scale-audit-v2](./scale-audit-v2.md) L2.

---

## L5. Node ids sort as text

**Severity:** Low. **Kind:** Robustness. **When:** Latent (ten or more nodes). **Status:** Open. [Back to summary](#issues)

`repl_node.node_id` is text and `load_copies`, `pool_nodes`, and `Writer::copies_at_head` order by it, so `10` sorts before `2`. "The first copy in node order" (`verify_rows` picks its reference that way) and every `ORDER BY node_id` are then not in numeric order. Deterministic, so not a correctness bug; an `ORDER BY node_id::bigint` (ids are digits) makes the order the one people read.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L8.

---

## L6. An epoch flip opens `in_sync` copies on empty databases

**Severity:** Low. **Kind:** Robustness. **When:** Latent (every graph copy wiped and rebuilt). **Status:** Open. [Back to summary](#issues)

`flip_epoch` inserts the new epoch's copies as `in_sync` before their databases exist. `ensure_schema` creates the databases, then `rebuild_queue` replays the history into them; until the replay ends, the copies are `in_sync` and empty, so a word search on the new epoch returns no rows from those shards with no `partial`. **Fix.** Insert the new epoch's copies as `joining` and let `rebuild_queue` (or `align_copy`) move them to `in_sync` once the replay reaches the head.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L9.

---

## L7. SQL text and node responses reach the log

**Severity:** Low. **Kind:** Security / info. **When:** Live. **Status:** Open. [Back to summary](#issues)

`query_json`, `exec`, and `raw` add the whole statement to the error context (`query {sql}`); `http::import` logs up to 400 characters of the node's response; `GraphOwner::lost` prints the tags. Read statements carry no data today, but a read built from a caller's text (M19) would, and an import response can echo rows. Keep the statement's first keyword and its length in the context, not its text; log tag counts, not tags.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L10.

---

## L8. Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry and a paused copy hangs the job runner

**Severity:** Low. **Role:** Performance. **When:** Latent (a node that drops packets without a reset: crash, pause, partition). **Status:** Open. [Back to summary](#issues)

**Where:** Code: `link::cached`, `link::dial`, `Cluster::conn` in [link.rs](../../../../crates/surrealastic/src/link.rs) / [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); the unbounded callers `LaneCopy::catch_up`, `fences_through`, `answers`, `rederive_head`, `common_against` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `build_copy` → `run_body`, `remove_database`, `apply_nodes` in [layout.rs](../../../../crates/surrealastic/src/layout.rs). The gate itself is [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads).

**Flow.**

1. `link::cached` releases its lock before dialing, so every concurrent miss dials and signs in: every lane, the probe and the router dial concurrently after a `disconnect`. `link::dial` has no connect or signin timeout, and `query_timeout` does not apply to the WebSocket engine (E11: a dial to a black-holed address did not return within 3 s).
2. A node that drops packets makes each send wait 8 s; the lane is serial, so the entries queued behind the first fail one by one.
3. While a catch-up is hung on its dial the copy is `catching`, so `Writer::write` keeps it as a target and the lane's channel grows with every write. `LaneCopy::catch_up`, `fences_through`, `answers`, and `rederive_head` await `cluster.conn` unbounded.
4. A `divergent` reply whose `common_against` then hits a paused copy never returns, so the job runner is stuck; a refill pausing mid-`run_body` hangs the probe task holding the shard's apply lock; a paused replaced home stops placement for every set.

**Fix.** Wrap connect and signin in `tokio::time::timeout(PROBE_DIAL)` inside `cached` (a 2 s connect timeout), single-flight the dial per node (a per-node `OnceCell`), keep a negative cache for one probe interval, and cap a catching copy's queue at `lag_entries` with overflow to `lagging`. Give `rederive_head` and `common_against` the per-call-class timeout of [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads).

**Test:** E11 as a regression: point one copy's url at a non-routable address, start a catch-up and five writes — today each takes 8 s and `cluster.dials()` grows per send; after, `conn` to a black hole fails within ~2 s and `dials()` grows by one.

**Merges:** scale-audit-skilled L5; scale-audit-v2 M9 (the timeout step) and L6 (the single-flight bullet).

---

## L9. Small hardening gaps

**Severity:** Low. **Role:** Security / Robustness. **When:** Latent. **Status:** Open. [Back to summary](#issues)

- **A shared `VENUS_GRAPH_HOLDER`.** `holder_name` returns the configured name verbatim and `claim_lease` treats the same holder as a renewal; two processes with one configured name both hold one fence and are both "the writer" (monitor review H2 fixed the pid case; the configured case is unenforced). With it, a panicking job leaves the row `pending` with that fixed owner on every restart ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever), [M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies)). Fix: append a per-process nonce even when configured.
- **Public testing surface in release builds.** `testing_copy_urls`, `testing_node_url`, `freeze_map`, `raw`, and `apply` are public in release builds: a caller can redirect reads and the root signin to any URL. Fix: gate them under `fault`.
- **A `Notified` pinned without `enable()`.** `LaneCopy::catch_up` pins a `Notified` before the source read but never calls `enable()`, so a `notify_waiters()` before the first poll is lost and the wait can run to `SOURCE_WAIT` (8 s). The write gate has the same shape without a yield, so it is safe in practice. Fix: `wait.as_mut().enable()`.
- **A Postgres error after the entry is issued.** `Writer::write`'s `lags` loop propagates a failed `set_copy_state` for a lagging copy with `?`, so the caller gets `Err` (and `unsettle` drops) while copies may still commit; `occupied` is never set, the copy is not settled, and the job is re-run at a new lsn — an input to [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there). Fix: log and continue, as the `mark_lagging` branch (the resend branch) in the same function does.
- **`unseen_since` is never reset.** `admit_unseen`'s "silent for `down`" is measured from the claim: `unseen_since` is set once in `load_set` and never reset, contrary to its comment ([recover.md step 5](./recover.md#5-takeover), Done). Fix: reset it whenever the copy is seen.

**Merges:** scale-audit-skilled L1 (the holder and Postgres-error bullets); scale-audit-v2 L6 (three bullets) and L8 (the public-API bullet).

---

## L10. `Cluster::ensure` recreates the old database name after every switch

**Severity:** Low. **Role:** Architect. **When:** Latent (any copy rebuilt into a `__f{fence}` database). **Status:** Open. [Back to summary](#issues)

`Cluster::ensure` runs `link::ensure` on `repl_set.database`, not the database a copy serves; `ensure_one` calls it at every `Layout::open`. After a copy switched to `ws_1_0__1__f7` and the old `ws_1_0` was dropped, the next open re-creates `ws_1_0` as an empty shell with a state row at 0. `built_databases` never lists the set's own name, so nothing removes it. **Fix:** pass each copy's `copy.database` to `Cluster::ensure`. **Test:** rebuild a copy, drop its old database, reopen; `INFO FOR NS` must not list the old name.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L2.

---

## L11. The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets

**Severity:** Low. **Role:** Performance. **When:** Live (default `REPL_VERIFY_MS`; cost grows with tables, row size, and shard count). **Status:** Open. [Back to summary](#issues)

`Inner::verify_all` runs inline on the probe task after `probe_all`, so no probe tick happens while it runs; per set it reads `INFO FOR DB`, then per copy two `_repl:state` reads, then per table two `maint_raw` calls whose 50 rows (with heading bodies) are formatted to `String` and compared, under the 400 ms bound. A busy set moves between the before and after reads and the check is dropped. **Fix:** move `verify_all` to its own task; compare a server-side digest (`id`, `indexed_sha`, `string::len(body)`, `body_hash`, folded into one hash per table) and read full rows only after a mismatch; skip a set whose position moved since the last tick before any table read. **Test:** monitor harness with `verify = 1 s` and 50 headings × 10 KB bodies; count bytes read before and after.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L3.

---

## L12. `query_json` makes three copies of every result set; items are cloned about eight times before the first send

**Severity:** Low. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#issues)

`link::query_json` formats each result with `value.to_string()` to compare with `"NONE"`, then clones the `Value` for `from_value`; `entries_from_log` clones the row array again; the router converts the `Value` back to a `String` and venus-graph parses it again. On the layout side `commit_chunks`, `push_item`, `push_manifest`, `group_items`, `apply_in_order`, `drain_queue`, `pack_items`, and `Body::append` each clone item bodies, and `item_bytes` measures an item by serialising it to JSON. **Fix:** test `matches!(value, Value::None)` before formatting and convert by value; iterate `&rows`; return `serde_json::Value` from `Router::read_set`; pass items by value (`Vec<Item>` through `commit_chunks`, `group_items`, `pack_items`, `shard_body`) and cache the byte length in `Body` with a no-alloc estimator. Extends [scale-audit H5](./scale-audit-pass1.md#h5-commit-chunking-is-quadratic-in-items-and-statements).

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L4.

---

## L13. Small Postgres, SQL, and polling costs

**Severity:** Low. **Kind:** Performance. **When:** Live. **Status:** Open. [Back to summary](#issues)

- Every function in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs) opens its own `PgPool::connect` and never closes it; `serve` also opens one per call to `wiki_layout`.
- `store::layout_sets` filters with `left(set_id, length($1)) = $1`, which is not index-friendly; a `set_id >= $1 AND set_id < $1 || '{'` range (or a `db_id` column) uses the primary key. (`wiki_layout` / `copy_pairs` in Venus use `LIKE` with unescaped `%`/`_`: [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards), [L4](#l4-the-dev-shape-is-seeded-into-every-deployment).)
- No index on `repl_copy(node_id)`: the monitor's per-tick `node_database` and `drained_nodes` scan the table, and `live_database` in every snapshot does too. `monitor::tick` runs `drained_nodes`, `load_nodes` and `node_database` per node every second (eight queries per second with six nodes). Fix: `CREATE INDEX IF NOT EXISTS repl_copy_node ON repl_copy (node_id)`, one query per tick for all nodes, and cache `node_database` per snapshot.
- `store::migrate` re-runs `DROP CONSTRAINT … ADD CONSTRAINT` at every `Cluster::connect` under an `ACCESS EXCLUSIVE` lock. Fix: add a constraint only when missing.
- `Writer::catch_up_copy` polls `is_catching` every 20 ms for the length of a catch-up; the pump wakes every 200 ms to inspect an empty queue; `wait_through` sleeps 50 ms; `probe`/`sweep`/`place` are fixed-cadence sleeps. Fix: store the running job's `done_rx` in `CopyRt`; a `Notify` for the pump.
- `link::tls_config` reads and parses the CA file and builds a `ClientConfig` on every dial, with blocking `std::fs` on the runtime. Fix: build it once per `Cluster`.
- `Layout::read` walks shards serially with the full timeout each (the router's `read_layout` is parallel; not used by `serve`); `Layout::open` attaches and ensures every shard set serially; `probe_set` with `commit_trimmed > 0` re-reads set and copies from Postgres and TCP-probes each copy for every shard on every tick. Fix: `JoinSet` for `read_shard`; `buffer_unordered(8)` for attach; consult the remembered cursors before the live read.
- `search_sql` projects two `type::thing(...)` lookups per matched row before `LIMIT`, and `hydrate` overwrites both fields anyway; a hydrate that answers `behind` is treated as "no graph copy answered" and the hits are marked `unverified`. Fix: drop the two projections and batch-read `page` rows only in the `unverified` path; propagate `behind` as an error ([M16](#m16-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over)).
- `store::pool_health` groups over every set of a pool on every call; it is called per health check, not per read, so this is minor.

**Merges:** scale-audit L5; scale-audit-skilled L7; scale-audit-v2 L7 (the monitor-tick and cadence bullets) and L8 (the `Layout::read` bullet).

---

## L14. A refill reads every `_layout_item` row with its body

**Severity:** Low. **Role:** Performance. **When:** Latent (a large wiki: any shard refill, or a split that fills c new sets). **Status:** Open. [Back to summary](#issues)

`ItemPages::next` pages `SELECT item, tag, rids, body, commit … FROM _layout_item:{key}.. LIMIT 500` and `build_copy` keeps `fill.holds(key)`. For a 32 → 64 split each of the 32 new sets pulls the full item table, bodies included, to keep one sixty-fourth. **Fix:** a two-phase read: page `SELECT VALUE id FROM _layout_item` only, pick this shard's keys, then fetch bodies for those keys in batches; read through the maintenance socket. **Test:** seed 20k `_layout_item` rows with 2 KB bodies, refill shard 1; under `fault` no statement may return a `body` for an even key.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L6.

---

## L15. Design rules with no code, and `journal.rs` with no design

**Severity:** Low. **Kind:** Design. **When:** Live (planned steps); Latent (journal adoption). **Status:** Open. [Back to summary](#issues)

The split trigger (2 GB, 500k headings, p95), the split and epoch rebuild, nightly backups, the log archive, and the trim of graph logs are plan steps 14–15 and absent; `Config` carries `p95_target`, `backup_at`, and `archive_url` unused, and nothing writes `shard_count_next`. The unbounded graph log is what makes the whole-log reads ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths)) scale with history. [recover.md step 6](./recover.md#6-journal-storage) measured the segment journal; today only `journal_bench` uses it. `journal.rs` (a writer-local segment log) contradicts "the writer process holds no data" and should be removed or feature-gated until that step decides. If it is adopted: a record carries a magic word and lengths but no checksum, so a bit flip inside a body is replayed as a valid entry; `append` fsyncs per record (correct, and the reason to measure); `decode` bounds every length against the buffer (rechecked: no over-read).

**Fix.** Mark the rules as planned steps in scale.md; gate `journal.rs`; add a CRC32C over the record before adoption; decide in recover.md step 6 whether the module is kept.

**Merges:** scale-audit-skilled L8; scale-audit L7.

---

## Cross-role failure chains

Each chain was verified in source; the linked issues carry the fix.

1. **Text classification → self-fencing → no recovery.** An engine error echoing the word `fenced` ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text)) stops the writer for every set; the renew loop exits and the lease lapses within 10 s; the process never re-opens its layouts ([H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)), so a single-process deployment loses writes until a restart while looking healthy.
2. **Unbounded log → whole-log read → cap → misclassified error.** The graph log is untrimmed by design; `report_lost` and `fences_through` read it whole ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths)); past 64 MiB the SDK resets the socket and reports `Db(Io(…))`, which [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) turns into a refusal — so a divergent copy on a long-lived wiki is "refused" by its own rebuild and a behind copy is caught up without a divergence check.
3. **Shared gate → head-of-line blocking → wrong verdicts.** One mutex per node ([H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads)) puts every request behind slice reads, refills and big entries; the 400 ms claim read then counts a busy copy as `Miss`, the 2 s router read ejects a healthy node, and the 400 ms maintenance bound ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)) cancels the very delete that would shrink the log.
4. **Crash mid-claim → stranded queue.** A panic in `project` ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)) or a kill between `claim_job` and its release leaves `owner` set; neither the next holder nor the sidecar's flush can reclaim it ([M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies)).
5. **Deployment delta → total outage.** A hostname or `wss://` URL makes `node_ready` false for every node; the monitor and the layout agree that everything is `down` and writes and reads stop ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)).
6. **Chunk cliff → stalled writer → renewal noise.** Past 256 items the commit costs ~16 ms per item of CPU before the first entry is sent ([H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item)); during that time the job holds the claim, `graph_jobs` is re-queued on any interruption, and the `_layout_commit` rows of a partially committed job strand on a later-chunk failure ([H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)).

## Verification experiments

Edge-case tests derived from the Domain Context Profile and executed during the review to confirm or disprove hypotheses. Scratch tests were removed after running; the three source files that carried in-module tests were restored to their recorded sizes and the working-tree diff hash re-checked.

| # | Target / Issue | Edge-case test | Outcome | Observed result |
| --- | --- | --- | --- | --- |
| E1 | H1 | `SendError::from` on `Db(Io(ConnectionReset))` and five engine texts (in-module unit test) | Confirmed | `I/O`, memory threshold, read-and-deletion-only, datastore transaction, "I/O error: connection reset" → `Body`; only "no space left" → `Resource` |
| E2 | M5 | `apply` a body whose `UPSERT` result text contains `status: ok`, then the same with a later `THROW` | Disproved | Genuine `Ok(applied_lsn 1)` and `Err(boom)`; inside the guarded transaction SurrealDB returns only `NONE` and the `RETURN` objects (`num_statements() = 4`), so body results never reach `parse_reply` |
| E3 | M5 | `apply` a type error on the value `fenced`; `write(THROW "fenced")`; a second write | Confirmed | `ApplyReply { status: Fenced }`; `Err("fenced")` with `is_stopped = true`; next write `Err("writer stopped")` |
| E4 | H13 | 20 entries of 3.9 MiB, B lagging, `catch_up` (17 entries as the control) | Confirmed | `catch_up()` → `Err(catch-up source read …)`; B stayed `lagging` at `_repl:state (0,0,1)` for 25 s, `catch_up_reads = [(1, 20)]`; the 17-entry control caught up in 21 s |
| E5 | H15 | `commit_chunks` on 250, 500, 1 000, 2 000 Venus-shaped items | Confirmed | 0.04 s; 7.86 s; 16.20 s; 31.83 s — a cliff past 256, then ~16 ms per item |
| E6 | H11 | 12 000 entries on two copies, `retain` twice | Confirmed | `Ok(())` in 1.0 s each, `trims +0`, all 11 998 rows still present |
| E7 | M12 | `claim_job` as A, move the lease to B, claim as B, repeat after a coalescing upsert | Confirmed | `Some`, then `None`, then `None`; row `pending`, owner `holder-a` |
| E8 | M1 | `ack = 0` set with `RejectBodyAlways`; `shard_for(1, 0)` | Confirmed | `write` → `Ok(1)`, `_repl:state (0,0,1)`, no log row, copy `refused`; `shard_for` panics |
| E9 | H1 | `Router::read_set` with `THROW "connection closed"`, then a plain read | Confirmed | `Err("timeout")`, then `Err("behind")` — the node was ejected |
| E10 | M18 | `import_failed` on two truncated JSON bodies | Confirmed | `false` (accepted) for both; a real `ERR` → `true` |
| E11 | L8 | `Cluster::conn` to a black-holed address under a 3 s timeout | Confirmed | Did not return within 3 s |
| E12 | H10 | Eight concurrent `SLEEP 500ms` on one node through `raw` | Confirmed | 4.04 s (serialised; ~0.5 s if multiplexed) |
| E13 | M6 | `run_job` with duplicate block ids ×3; a block id `h-2` in a spawned task | Confirmed | `Err("heading block id h2 repeats")`, `attempts` 1→3, row `pending`; `h-2` panicked at `project.rs` `quoted_bare`, row left `pending` with `owner` set |
| E14 | M11 | Old writer `force_lagging` after the lease moved to a new holder | Confirmed | `repl_copy.state` became `lagging` |
| E15 | M2 | `raw` with a namespace containing `⟩; USE DB …; REMOVE TABLE victim; USE NS ⟨` | Confirmed | Returned `1`; `victim` table removed on the node |
| E16 | H7 | `node_ready` on six URL forms of the live node | Confirmed | `true` for `IP:port` and `http://IP:port`; `false` in microseconds for `ws://`, `wss://`, `localhost`, `http://localhost` |
| E17 | C2 | Three graph copies, two wiped, the third paused at the claim | Blocked | Needs the `GRAPH_COPIES=3` harness; sketch kept under C2 |
| E18 | M18 | Truncated import under a real TLS listener | Blocked | Needs TLS infra; the classifier is covered by E10 |

## Coverage map

From the third pass's scenario-to-test mapping ("name" means the test was located by name, its body not read) and the second pass's plan-evidence table. scale.md has no test scenarios of its own; its rules are tested through the plan's steps. Suites were not re-run in any pass.

| Documented scenario / rule | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| Step 4 placement, weight, zones, draining, body rule | `pure.rs`: `placement`, `weight`, `zones`, `draining`, `body_rule` | homes, zone rule, the five refusals | `SET n = n + 1` not refused ([M3](#m3-the-body-rule-is-a-denylist-of-four-patterns)) |
| Step 4 lease, fenced, gap, already, divergent, atomic, range read, ack policy, one in flight, lag, TLS | `live.rs`: `lease`, `fenced`, `gap_already_divergent_atomic`, `range_read`, `ack_policy`, `one_copy_down`, `one_in_flight`, `lag_max`, `tls` (names) | step 4 scenarios | TLS covers `dial_wss` only; `node_ready` with `wss://` or a hostname untested ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)) |
| Step 5 modulo, dual, entry limit, paged reads, commit returns, queue order, key collision, cursor, fresh read, refill | `layout.rs`: `modulo`, `dual_grouping`, `entry_limit`; `layout_live.rs`: `commit_returns_and_queued_apply`, `queue_order_under_revive`, `item_table_collision_and_delete`, `cursor_and_fresh_read`, `empty_shard_refills_from_the_commit_set`, `refill_applies_commits_after_l0` (names) | queue semantics, refill, cursor | multi-chunk commit failure untested ([H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); jobs past 300 small docs untested ([H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item)) |
| Step 6–7 project, job release, serve | `project.rs`: `project_live` (body), `graph_not_acked_job` (body), `serve_holds` (name); `enqueue.rs`: `row_after_flush`, `cluster_down`, `one_claim` (bodies) | outcomes on real copies; release on a clean failure | crash between claim and release untested ([M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies)); standby takeover never asserted ([H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)) |
| Step 8–9 router | `query.rs`: `merged_words`, `one_doc`, `exact_lookup`, `spread`, `failover`, `hedge`, `fresh_read`, `partial`, `pack_lag`, `graph_down`, `dropped_hit`, `postgres_down`, `map_reload` (names) | router outcomes incl. Postgres down | `one_doc` asserts elapsed < 3.5 s |
| recover 1–5 catch-up, snapshot stages, occupied lsn, hole, takeover | `recover.rs`: `catch_up`, `batch`, `wiped_trimmed`, `l0_before_export`, `source_too_low`, `occupied_lsn_holds_the_set`, `refused_copy`, `hole`, `fence_first`, `takeover`, `a_divergent_tip_is_quarantined` (names) | stage machine, fence-first, ack gate | whole-log reads only on tiny logs ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths)); slices over 64 MiB untested ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)) |
| recover 7–8 divergence, shard repair | `recover.rs`: `behind_is_catch_up`, `common_point`, `extra_row_gone`, `lost_before_remove`, `hole_skipped`, `version_mismatch`, `schema_drift`, `rejected_after_rebuild`, `shard_divergent`, `queued_takeover`, `acked_copy_gone` (names) | detect, rebuild, ladder, refill not sibling | a refusal on replay untested ([M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder)); wiped majority with a silent survivor untested ([C2](#c2-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference-and-destroyed)) |
| recover 9 retention | `recover.rs`: `retention`, `retention_cap`, `refill_after_trim`, `the_log_size_alert`, `rows_that_differ_are_found_and_rebuilt` (names) | trim rules on ≤ 100 entries | ranges past a few thousand entries untested ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)); `_layout_commit` on graph sets untested ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)) |
| Step 11 monitor, step 12 third node, step 13 graph copies | `monitor.rs`: `monitor_states`, `sweep`, `one_monitor`, `down_skips`, `red` (bodies); `third_node.rs`: all nine scenarios (bodies); `graph_copies.rs`: `majority_ack`, `no_lost_ack`, `divergent`, `short_of_ack`, `quorum_wait`, `fresh_read` (bodies) | states, health, rendezvous, replacement, ack 2 of 3, `lost` re-run | a stale writer writing copy state untested ([M11](#m11-copy-state-writes-are-not-lease-guarded-and-a-fenced-layout-keeps-writing)) |

| Step 6 `Entry limit` (300 small docs → 2 entries) | Chunking by item count | A later chunk's failure is not exercised ([H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); the cut at statement boundaries inside one document is not asserted; nothing past 300 small docs is timed ([H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item)) |
| Step 10 `Atomic`, `Already`, `Fenced` | The guard's replies on a direct send | No test sends a *different* body at an lsn a copy already holds ([C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there)) |
| Step 10 catch-up tests | Replay from a source copy's log | No test plants a corrupt or reserved-table body in the source log ([H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist), [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table)) |
| Step 10 `rows_that_differ_are_found_and_rebuilt` | `verify_rows` finds an edited row | No test gives the reference a hostile table list ([H4](#h4-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies)); no test on a large set under the 400 ms bound ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands), [L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets)) |
| Step 11 `Sweep` | A moved position is stored | Not that position writes stay off the notify path ([M15](#m15-the-position-sweep-fires-notify-repl_map-for-every-moved-copy-every-process-reloads-the-whole-map)) |
| Step 12 `Restart in delay`, `Draining` | Copies move after the delay | No test for a copy that reports a huge fence ([H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever)), `ack = 0` ([M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics)), or a shard entry every copy refuses ([M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)) |

**Rules with no test located:** reply and error classification by text ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text), [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes)); degenerate `ack` / `shard_count` rows ([M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics)); the HTTP import classifier ([M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)); `quote_ident` with `⟩` ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)); a `joining` copy never a source; catch-up refusal on replay ([M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder)).

## Timing dependent tests

From the senior pass; the most fragile first.

| Test | Relies on |
| --- | --- |
| `monitor.rs` `monitor_states` | `suspect_at >= PROBE × 2`, then a loop that reads `node_state` and `copy_states` as two queries and asserts copies are still `in_sync` whenever the state reads `suspect`; the monitor's `down` write and the writer's `mark_down` can land between the two queries |
| `monitor.rs` `suspect` | a 5 s pause: `suspect` needs ~3 s, leaving ~2 s for a router reload plus 21 reads and a search |
| `monitor.rs` `one_monitor` | takeover within `LEASE + PROBE × 2` (12 s for a 10 s lease) |
| `query.rs` `map_reload`, `cancel_releases`, `hedge_error_keeps_primary`, `failover_only` | a 1 s `NOTIFY` window under six containers; a positive assertion after a fixed 50 ms; lower-bound elapsed assertions on server `SLEEP` granularity |
| `graph_copies.rs` `divergent` | `drop(old); sleep(500 ms); expire_lease` — the old writer's resend round must drain within 500 ms (the comment acknowledges the race); `majority_ack` uses a 3 s `!is_finished` |
| `recover.rs` `an_unseen_copy_stops_blocking_after_down` and the wiped variant; the failed-renew test | `sleep(1200 ms)` with `down = 1 s` before a positive write; `fail_renews(25)` then `sleep(2500 ms)` against a 2 s lease |
| `layout_live.rs` `write_path_does_not_dial`, `the_monitor_probe_keeps_its_own_socket`, `a_stale_down_row_gives_way_to_the_layout_probe`, `layouts_share_one_listener`, `two_rebuilds_of_one_copy_take_turns` | `sleep(500 ms)` then `dials()` unchanged (any background dial fails it); `PROBE × 5` in 2.5 s; a 2.5 s wait against `down = 2 s` |
| `live.rs` `ack_policy`, `late_timeout` | a 400 ms window in which the paused copy must not let an `ack 2` write return; the paused copy is still `in_sync` right after the `ack 1` write returns, racing the 8 s send timeout |

## Doc updates

Taken decisions and proposed fixes, to land in the design when they are written:

- [scale.md — defaults](../scale.md#defaults): `REPL_CATCHUP_BYTES` ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)); `REPL_LOG_ALERT_BYTES` ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)); a per-item size cap under `REPL_ENTRY_BYTES` ([H2](#h2-one-oversized-document-wedges-a-wikis-writes)); `REPL_SPOOL_DIR` if a spool stays ([M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)); the reader credential pair ([M20](#m20-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only)); the SDK's 64 MiB `max_message_size`, named once it is set explicitly ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)); per-knob minimums ([L2](#l2-numeric-environment-values-wrap-silently-and-configuration-knobs-accept-zero)).
- [scale.md — protocol](../scale.md#protocol): the probe resolves host names and speaks TLS ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)); guard replies carry a marker ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text)); "requests multiplexed" is not what `Conn::gate` does, and with D4 taken becomes "live entries alone on the gated socket; maintenance traffic on a per-node pool; a per-node throughput bound" ([H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads), D4 taken).
- [scale.md — guarded write](../scale.md#guarded-write): the `already` branch compares a body digest; `_repl_log` gains that field ([C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), D2 taken); errors are classified by variant, not by text ([H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes)).
- [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack): a transport miss on a sent lane is an unknown outcome. The lsn stays occupied and the same body is resent until ack. The head is not rolled back (D1 taken, [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there)).
- [scale.md — write path](../scale.md#write-path): each commit chunk fans out when it commits, and chunks split at document boundaries (D3 taken, [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); step 1 "nothing is sent to a shard" holds for one-chunk jobs only until [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) lands, and `Layout::write`'s own "a larger job is several entries … the shards apply once" is not in the design; a shard entry every copy refuses is parked and reported only once D6 is taken ([M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)); step 4 "the write path reads only memory … drains that shard's queue first" is not what `trimmed_behind` does ([M13](#m13-the-shard-backlog-is-unbounded-in-memory-loaded-whole-at-takeover-and-drained-inline-on-the-write-path)).
- [scale.md — catch-up](../scale.md#catch-up): slices are bounded by bytes as well as count ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)).
- [scale.md — Postgres tables](../scale.md#postgres-tables): `ack BETWEEN 1 AND copies`, `shard_count > 0` constraints ([M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics)); the fence raise is bounded ([H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever)); `namespace`, `database`, and `node_id` are validated ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)).
- [scale.md — refused body](../scale.md#refused-body): repairs retry with backoff; `refused_again` copies are replaced after the delay ([M8](#m8-repairs-have-no-retry-and-refused_again-is-never-repaired-or-replaced)); a refusal on replay enters the ladder ([M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder)); the snapshot is checked for truncation before the switch ([M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)).
- [scale.md — guarded write, body rule](../scale.md#guarded-write): the allowlist and the refused session variables ([M3](#m3-the-body-rule-is-a-denylist-of-four-patterns)); `rids` are record ids of non-`_` tables ([M4](#m4-rids-are-deleted-with-no-table-allowlist)); the invariant "same result when applied twice" is enforced only for the five listed forms ([M3](#m3-the-body-rule-is-a-denylist-of-four-patterns)).
- [scale.md — log retention](../scale.md#log-retention): say whether `_layout_commit` on a graph set is trimmed before step 14 (D9, [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)); the age cut is a field scan until it is rewritten, and the trim runs under a budget that lets it land ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)); the commit-set body layout follows D7 ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)).
- [scale.md — divergence](../scale.md#divergence) and [divergence.md step 2](./divergence.md#2-detect): "walking down from `tip`" — the code reads the whole log first; when `report_lost` fails, `lost` is never called, which the doc does not contemplate ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths)).
- [scale.md — Writer takeover](../scale.md#writer-takeover) and [Restore, case by case](../scale.md#restore-case-by-case): add "a majority wiped, the last copy silent" ([C2](#c2-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference-and-destroyed), D8); "Copy state is written by that wiki's writer" needs the lease predicate to be true ([M11](#m11-copy-state-writes-are-not-lease-guarded-and-a-fenced-layout-keeps-writing)); an epoch's copies start as `joining`, not `in_sync` ([L6](#l6-an-epoch-flip-opens-in_sync-copies-on-empty-databases)).
- [recover.md step 3](./recover.md#3-occupied-lsn) and [step 4](./recover.md#4-hole): the resource-error list is a substring list that misses the engine's own texts ([H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes)); [step 5](./recover.md#5-takeover) Done: `unseen_since` is not reset as described ([L9](#l9-small-hardening-gaps)); [Retention](./recover.md#9-retention): the trim must land under its budget ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)).
- [README — Running `venus-graph serve`](./README.md#running-venus-graph-serve): workspace ids and node ids are validated ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)); the default credentials are refused off loopback ([L1](#l1-default-root-credentials-and-plaintext-transport)); "stands by for … any writer lease that expires" is not implemented ([H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)); `REPL_TLS_CA` "empty uses the default web PKI roots" is false ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)).
- [plan.md step 6](./plan.md#6-step-project): add `block_id` validation and an attempt cap to the "failure that would repeat" rule ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)); [step 7](./plan.md#7-step-enqueue): a crashed claimant's row is not reclaimable ([M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies)); [step 13 Non-goals](./plan.md#non-goals): "the hook restores from backup, then re-runs fixture jobs" — `GraphOwner::rebuild` is a no-op until step 14 (only `lost` re-queues) ([C2](#c2-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference-and-destroyed)); steps 14–15 are where the missing rules of [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design) land.
- [plan.md — shape](./plan.md#shape): the dev shape is seeded into every deployment until fixed ([L4](#l4-the-dev-shape-is-seeded-into-every-deployment)).


## Escalation

The security lens found more than a couple of real vulnerability classes rather than robustness gaps — reply and error classification by text at the SurrealDB boundary ([H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes), [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text)), unguarded copy-state writes from a stale writer ([M11](#m11-copy-state-writes-are-not-lease-guarded-and-a-fenced-layout-keeps-writing)), and injection sinks at the map and API boundaries ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards), [M20](#m20-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only)). The trust boundary that changed most with steps 10–13 is the one between SurrealDB replies and the writer's state machine; this target should be escalated to `security-audit-review`, with taint tracking from `SendError` and `parse_reply` through `classify` to `repl_copy.state`, once H1 and M5 are fixed so the audit reviews the variant-based classifier rather than the substring one.

## Merged issue index

Where each item of this file comes from: [scale-audit-pass1](./scale-audit-pass1.md) ("pass 1", the first audit), [scale-audit-skilled](./scale-audit-skilled.md) ("skilled"), and [scale-audit-v2](./scale-audit-v2.md) ("v2"), by their old ids. An old id in those files maps to the item on its row here.

| Item | Title | Merged from |
| --- | --- | --- |
| [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there) | A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there | skilled C1 |
| [C2](#c2-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference-and-destroyed) | A silent survivor of a wiped graph majority is rebuilt from an empty reference and destroyed | v2 C1 |
| [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) | Engine, I/O, and statement errors are classified by substring: engine errors count as body rejections and link words eject nodes | pass 1 L3, v2 H3, v2 L1 |
| [H2](#h2-one-oversized-document-wedges-a-wikis-writes) | One oversized document wedges a wiki's writes | pass 1 H2 |
| [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) | A malformed stored body is replayed as empty, skipped, or fails every refill, depending on the table | skilled H6, v2 M7 |
| [H4](#h4-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies) | `verify_rows` splices table names a peer returns into SQL sent to other copies | skilled H1 |
| [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist) | A body read from a peer is replayed under the writer's fence with only the denylist | skilled H2 |
| [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever | skilled H5 |
| [H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal) | The health probe rejects hostnames and TLS URLs and needs an IP literal | pass 1 H1, v2 H1 |
| [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | A job larger than one entry strands its committed chunks off every shard | skilled H3, v2 M2 |
| [H9](#h9-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor) | `serve` never reclaims a writer lease and opens layouts before the router and monitor | v2 H2 |
| [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads) | One gated socket per node serialises every wiki's writes and reads | skilled H4, v2 M9 |
| [H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands) | Retention scans and trims under a 400 ms cap inline on the write path, so a trim of more than a few thousand rows never lands | skilled M2, v2 H7 |
| [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths) | Whole-log reads on the claim and rebuild paths | v2 H4 |
| [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) | Catch-up reads a whole batch of bodies by count through the live socket, and a slice over 64 MiB resets the connection | pass 1 H3, v2 H5 |
| [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | The graph set stores every item body four times per commit, and neither `_repl_log` nor `_layout_commit` is ever trimmed | pass 1 H4, v2 M1 |
| [H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item) | Commit chunking is quadratic in items and statements: past 256 items about 16 ms per item | pass 1 H5, v2 H6 |
| [M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics) | Degenerate map rows: `ack = 0` acks a write with nothing committed, `shard_count = 0` panics | skilled M1, v2 M8 |
| [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards) | Operator strings reach SurrealQL as identifiers and HTTP as headers, and `LIKE` patterns as wildcards | pass 1 M5, v2 L3 |
| [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns) | The body rule is a denylist of four patterns | pass 1 M6 |
| [M4](#m4-rids-are-deleted-with-no-table-allowlist) | `rids` are deleted with no table allowlist | pass 1 M10 |
| [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) | Guard replies are recognised by substring in arbitrary server text | pass 1 M11, v2 M5 |
| [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever) | Bad inputs panic instead of failing the job, and a repeating job error is retried every second forever | pass 1 M4, pass 1 M7, v2 L4 |
| [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | A shard entry every copy refuses blocks that shard's queue forever | skilled M3 |
| [M8](#m8-repairs-have-no-retry-and-refused_again-is-never-repaired-or-replaced) | Repairs have no retry, and `refused_again` is never repaired or replaced | skilled M4 |
| [M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder) | A catch-up refusal never enters the refused repair ladder | v2 M6 |
| [M10](#m10-rebuild_queue-errors-fail-layoutopen-so-a-slow-search-copy-takes-the-graphs-writer-down) | `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down | skilled M7 |
| [M11](#m11-copy-state-writes-are-not-lease-guarded-and-a-fenced-layout-keeps-writing) | Copy-state writes are not lease-guarded and a fenced layout keeps writing | v2 M3 |
| [M12](#m12-a-graph_jobs-row-is-stranded-when-its-claimant-dies) | A `graph_jobs` row is stranded when its claimant dies | v2 M4 |
| [M13](#m13-the-shard-backlog-is-unbounded-in-memory-loaded-whole-at-takeover-and-drained-inline-on-the-write-path) | The shard backlog is unbounded in memory, loaded whole at takeover, and drained inline on the write path | pass 1 M8, pass 1 M9, v2 M10 |
| [M14](#m14-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send) | The guarded-write reply echoes every row, and every entry is validated, serialised, and echoed several times per send | pass 1 L6, skilled M5 |
| [M15](#m15-the-position-sweep-fires-notify-repl_map-for-every-moved-copy-every-process-reloads-the-whole-map) | The position sweep fires `NOTIFY repl_map` for every moved copy; every process reloads the whole map | skilled M6, v2 L7 |
| [M16](#m16-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over) | Reads after a database switch fail as statement errors instead of failing over | skilled M9 |
| [M17](#m17-every-write-costs-every-shard-a-transaction-cursor-only-for-shards-without-items) | Every write costs every shard a transaction, cursor-only for shards without items | skilled M10 |
| [M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer) | The snapshot transport trusts its temp file, a truncated transfer, and an unbounded peer | pass 1 M1, skilled M8, v2 M11 |
| [M19](#m19-reader-inputs-have-no-size-limits) | Reader inputs have no size limits | pass 1 M2 |
| [M20](#m20-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) | Every connection signs in as SurrealDB root, and reads are not proved read-only | pass 1 M3, v2 L8 |
| [M21](#m21-the-http-client-reads-responses-whole-and-has-no-response-size-cap) | The HTTP client reads responses whole and has no response size cap | pass 1 M12 |
| [L1](#l1-default-root-credentials-and-plaintext-transport) | Default root credentials and plaintext transport | pass 1 L1 |
| [L2](#l2-numeric-environment-values-wrap-silently-and-configuration-knobs-accept-zero) | Numeric environment values wrap silently, and configuration knobs accept zero | pass 1 L2, v2 L5 |
| [L3](#l3-serve-handles-only-ctrl-c) | `serve` handles only Ctrl-C | pass 1 L4 |
| [L4](#l4-the-dev-shape-is-seeded-into-every-deployment) | The dev shape is seeded into every deployment | v2 L2 |
| [L5](#l5-node-ids-sort-as-text) | Node ids sort as text | pass 1 L8 |
| [L6](#l6-an-epoch-flip-opens-in_sync-copies-on-empty-databases) | An epoch flip opens `in_sync` copies on empty databases | pass 1 L9 |
| [L7](#l7-sql-text-and-node-responses-reach-the-log) | SQL text and node responses reach the log | pass 1 L10 |
| [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner) | Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry and a paused copy hangs the job runner | skilled L5 |
| [L9](#l9-small-hardening-gaps) | Small hardening gaps | skilled L1, v2 L6 |
| [L10](#l10-clusterensure-recreates-the-old-database-name-after-every-switch) | `Cluster::ensure` recreates the old database name after every switch | skilled L2 |
| [L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets) | The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets | skilled L3 |
| [L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send) | `query_json` makes three copies of every result set; items are cloned about eight times before the first send | skilled L4 |
| [L13](#l13-small-postgres-sql-and-polling-costs) | Small Postgres, SQL, and polling costs | pass 1 L5, skilled L7 |
| [L14](#l14-a-refill-reads-every-_layout_item-row-with-its-body) | A refill reads every `_layout_item` row with its body | skilled L6 |
| [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design) | Design rules with no code, and `journal.rs` with no design | pass 1 L7, skilled L8 |
| [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) | What happens to a tip lsn whose outcome is unknown | skilled D1 |
| [D2](#d2-who-checks-a-body-read-back-from-a-peer) | Who checks a body read back from a peer | skilled D2 |
| [D3](#d3-is-a-job-larger-than-one-entry-one-unit) | Is a job larger than one entry one unit | skilled D3 |
| [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) | How much maintenance traffic shares the live socket | skilled D4 |
| [D5](#d5-what-bounds-a-peer-supplied-fence) | What bounds a peer-supplied fence | skilled D5 |
| [D6](#d6-when-a-shard-body-is-refused-by-every-copy) | When a shard body is refused by every copy | skilled D6 |
| [D7](#d7-store-each-item-body-once-on-the-commit-set) | Store each item body once on the commit set? | pass 1 D1 |
| [D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) | Keep or rebuild a silent survivor of a wiped majority | v2 D1 |
| [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) | Trim the commit queue on graph sets before step 14 | v2 D2 |

**Partial merges (bullets of a grab-bag issue went to different items).**

- pass 1 M12: the credential bullet is in [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards) and the dump-size bullet in [M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer); the rest is [M21](#m21-the-http-client-reads-responses-whole-and-has-no-response-size-cap).
- skilled L1: the `https://` bullet is in [H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal), the snapshot deadline in [M18](#m18-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer), the shared holder and the Postgres error in [L9](#l9-small-hardening-gaps).
- v2 M9: the dial and request timeouts (its step 3, E11) are in [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner); the gate is [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads).
- v2 L6: the `send` timeout and the mid-fan-out bullets are in [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), the single-flight bullet in [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner), the rest in [L9](#l9-small-hardening-gaps).
- v2 L7: the trigger and placement bullets are in [M15](#m15-the-position-sweep-fires-notify-repl_map-for-every-moved-copy-every-process-reloads-the-whole-map), the `claim_job` DDL bullet in [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever), the monitor-tick and cadence bullets in [L13](#l13-small-postgres-sql-and-polling-costs).
- v2 L8: the router `accept_read` bullet is in [M20](#m20-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) and the public-API bullet in [L9](#l9-small-hardening-gaps) and [M20](#m20-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only); `rids` in [M4](#m4-rids-are-deleted-with-no-table-allowlist); `accept_sql` in [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns); `apply` in [M14](#m14-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send); `import` in [M21](#m21-the-http-client-reads-responses-whole-and-has-no-response-size-cap); `Layout::read` in [L13](#l13-small-postgres-sql-and-polling-costs).
- pass 1 L3 is in [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes); pass 1 L6 in [M14](#m14-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send); pass 1 L7 in [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design).


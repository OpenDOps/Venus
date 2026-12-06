# Search cluster review (skilled): scale.md against the code

> **Merged (2026-12-05).** This file's findings are merged into [scale-audit.md](./scale-audit.md), which is the record to work from. This file stays as the record of its own run; its old ids map to the merged ids through the [merged issue index](./scale-audit-pass1.md#merged-issue-index).


This review checks [scale.md](../scale.md), the whole-system design of the search cluster, against its implementation (`crates/surrealastic`, `crates/venus-graph`) on 2026-12-04. It was produced with the `design-code-review` skill: a rule inventory from the design's sections and its Do-not list, the code map of every source file, three role passes run as separate agents (architect, security lens, senior developer) briefed with the document and the code only, then every finding re-read in the code before it was kept.

**Method.** Static read. The live suites were not re-run (the containers are up, but each How command is per step and takes minutes); the review relies on the recorded board evidence. Findings already tracked in [scale-audit](./scale-audit.md), [third-node-issues](./third-node-issues.md), [graph-copies-review](./graph-copies-review.md), [monitor-issues](./monitor-issues.md), and [recover-spec-review](./recover-spec-review.md) are linked, not repeated. Rechecked and found clean: the guard script's check order and transaction; the takeover read set, fence storage, and reference election; the refused-body ladder; catch-up fence handling and one job per lane; retention floors and pins; build slot ordering; lease renew rules; router candidate choice and hedge; placement scoring and zone rule; monitor state transitions; `Body::append` parameter renaming; `Unsettle::drop`; the lock discipline in `Writer::write`'s issue path.

Code is referenced by function name and file, because line numbers move. **Live** issues happen under the defaults today. **Latent** issues name the precondition they need.

**Progress (2026-12-04).** Open: C1, H1–H6, M1–M10, L1–L8. Decisions taken: D1–D4 (the recommended option). Open decisions: D5, D6.

## Decisions

D1–D4 were taken on 2026-12-04, each the recommended option. The fixes for C1, H2, H3, and H4 below follow those choices. D5 and D6 are still open; their recommended option is listed first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) | What happens to a tip lsn whose outcome is unknown after transport errors? | **Taken:** keep it occupied and resend the same body until ack. Closed: convert it to a `hole`; roll the head back and reissue the lsn | [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body) | Taken |
| [D2](#d2-who-checks-a-body-read-back-from-a-peer) | Who checks a body read back from a peer's `_repl_log` before it is replayed? | **Taken:** the writer. Reserved tables are off limits, and a digest of the log row is compared at replay. Closed: the guard alone | [H2](#h2-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist), [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body) | Taken |
| [D3](#d3-is-a-job-larger-than-one-entry-one-unit) | Is a job larger than one entry one unit, or may its committed chunks stand alone? | **Taken:** fan out each chunk as it commits, and split at document boundaries. Closed: whole-job fan-out | [H3](#h3-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | Taken |
| [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) | How much maintenance traffic shares the socket that carries live entries? | **Taken:** a per-node pool, and maintenance reads on their own sockets. Closed: one socket per (node, database) | [H4](#h4-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads) | Taken |
| [D5](#d5-what-bounds-a-peer-supplied-fence) | What bounds a fence a copy reports to a claim? | Refuse to raise the lease fence past `current + 1 << 20` and fail the claim (recommended) · Raise without bound and rely on the operator (today) | [H5](#h5-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | Open |
| [D6](#d6-when-a-shard-body-is-refused-by-every-copy) | When every copy of a shard refuses the same body, skip it or hold the shard? | Park the commit in a dead-letter list, mark the shard yellow with the reason, keep applying later commits (recommended) · Hold the shard's queue and retry with backoff | [M3](#m3-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | Open |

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

## Issues

Ordered by severity. Role: the pass that found it.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body) | Critical | A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there | Architect / Correctness | Live (lost reply + other targets failing) | [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) taken, [D2](#d2-who-checks-a-body-read-back-from-a-peer) taken | Open |
| [H1](#h1-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies) | High | `verify_rows` splices table names a peer returns into SQL sent to other copies | Security / Injection | Latent (compromised or buggy copy) | — | Open |
| [H2](#h2-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist) | High | A body read from a peer is replayed under the writer's fence with only the denylist | Security / Poisoning | Latent (compromised source copy) | [D2](#d2-who-checks-a-body-read-back-from-a-peer) taken | Open |
| [H3](#h3-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | High | A job larger than one entry strands its committed chunks off every shard | Architect / Correctness | Live (multi-chunk job, later chunk fails) | [D3](#d3-is-a-job-larger-than-one-entry-one-unit) taken | Open |
| [H4](#h4-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads) | High | One gated socket per node serialises every wiki's writes and reads | Performance / Concurrency | Live | [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) taken | Open |
| [H5](#h5-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | High | A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever | Security / Validation | Latent (corrupt or hostile copy) | [D5](#d5-what-bounds-a-peer-supplied-fence) | Open |
| [H6](#h6-entries_from_log-turns-a-body-it-cannot-parse-into-an-empty-body-and-replays-it) | High | `entries_from_log` turns a body it cannot parse into an empty body and replays it | Security / Unmarshalling | Latent (corrupt or Display-mangled row) | — | Open |
| [M1](#m1-ack-0-acks-a-write-with-nothing-committed-and-shard_count-0-panics) | Medium | `ack = 0` acks a write with nothing committed; `shard_count = 0` panics | Security / Validation | Latent (operator edit, restore) | — | Open |
| [M2](#m2-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-the-age-cut-is-a-field-scan) | Medium | Retention scans and trims under a 400 ms cap, inline on the write path; the age cut is a field scan | Performance | Latent (long log) | — | Open |
| [M3](#m3-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | Medium | A shard entry every copy refuses blocks that shard's queue forever | Architect / Dead state | Latent (schema-refused shard body) | [D6](#d6-when-a-shard-body-is-refused-by-every-copy) | Open |
| [M4](#m4-repairs-have-no-retry-and-refused_again-is-never-replaced) | Medium | Repairs have no retry, and `refused_again` is never repaired or replaced | Architect / Dead state | Live (transient repair failure); Latent (second refusal) | — | Open |
| [M5](#m5-the-guarded-write-reply-echoes-every-row-and-is-formatted-and-lowercased-three-times) | Medium | The guarded-write reply echoes every row and is formatted and lowercased three times | Performance | Live | — | Open |
| [M6](#m6-the-position-sweep-fires-notify-repl_map-for-every-moved-copy) | Medium | The position sweep fires `NOTIFY repl_map` for every moved copy; every process reloads the whole map | Performance | Live | — | Open |
| [M7](#m7-rebuild_queue-errors-fail-layoutopen) | Medium | `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down | Architect / Availability | Latent (commit copy over 400 ms at open) | — | Open |
| [M8](#m8-a-truncated-export-is-accepted-as-a-complete-dump) | Medium | A truncated export is accepted as a complete dump | Architect / Correctness | Latent (source dies mid-export) | — | Open |
| [M9](#m9-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over) | Medium | Reads after a database switch fail as statement errors instead of failing over | Architect / Availability | Latent (map-reload window) | — | Open |
| [M10](#m10-every-write-costs-every-shard-a-transaction-cursor-only-for-shards-without-items) | Medium | Every write costs every shard a transaction, cursor-only for shards without items | Performance / Scale | Latent (many shards) | — | Open |
| [L1](#l1-small-hardening-gaps) | Low | Small hardening gaps: `https://` dialed as plaintext, a shared `VENUS_GRAPH_HOLDER`, no snapshot deadline, a Postgres error after the entry is issued | Security / Robustness | Latent | — | Open |
| [L2](#l2-clusterensure-recreates-the-old-database-name-after-every-switch) | Low | `Cluster::ensure` recreates the old database name after every switch | Architect / Hygiene | Latent (any rebuilt copy) | — | Open |
| [L3](#l3-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets) | Low | The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets | Performance | Live | — | Open |
| [L4](#l4-query_json-makes-three-copies-of-every-result-set) | Low | `query_json` makes three copies of every result set; items are cloned about eight times before the first send | Performance | Live | — | Open |
| [L5](#l5-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry) | Low | Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry | Performance / Async | Latent (partition) | — | Open |
| [L6](#l6-a-refill-reads-every-_layout_item-row-with-its-body) | Low | A refill reads every `_layout_item` row with its body and discards `shard_count − 1` of them | Performance / Scale | Latent (large wiki) | — | Open |
| [L7](#l7-small-database-and-polling-costs) | Low | Small database and polling costs: no `repl_copy(node_id)` index, DDL per claim tick, 20 ms and 200 ms polls, TLS config per dial, serial shard reads | Performance | Live | — | Open |
| [L8](#l8-design-rules-with-no-code) | Low | Design rules with no code: split trigger, backups, graph trim; `journal.rs` contradicts "the writer holds no data" | Architect / Conformance | Live (planned steps) | — | Open |

## Fix order

1. **C1** with **H6**. The only finding that silently diverges copies on an honest path. Taken D1: no head rollback over a sent lsn; resend the same body until ack. Taken D2: a digest on the log row. Abort the apply task on timeout. Fail on an unparseable body.
2. **H1**, **H2**, **H5**, **M1**. Trust-boundary fixes at the peer and Postgres row edge: identifier allowlist in `verify_rows`, reserved tables off limits to replayed bodies, a fence ceiling, policy row validation.
3. **H3**, **M3**, **M4**, **M7**. Dead states and availability on the layout. Taken D3: fan out each chunk as it commits, and split at document boundaries. Then the dead-letter for refused shard entries, repair retry, and best-effort `rebuild_queue`.
4. **H4**, **M2**, **M5**, **M6**. Throughput. Taken D4: a per-node pool, live entries alone on the gated socket, maintenance on its own sockets. Then retention off the write path with bounded ranges and no scan, `RETURN NONE` and a cheap reply parse, and row-level notify triggers.
5. **M8**, **M9**, **M10**, **L1**–**L8**. Correctness windows and cleanups.

---

## C1. A rolled-back lsn is reissued while a copy may hold the first body

**Severity:** Critical. **Role:** Architect. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## H1. `verify_rows` splices table names a peer returns into SQL sent to other copies

**Severity:** High. **Role:** Security. **When:** Latent (a compromised or badly buggy copy that is the lowest node id among a set's in-sync copies, since `verify_rows` picks the reference in node order). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## H2. A body read from a peer is replayed under the writer's fence with only the denylist

**Severity:** High. **Role:** Security. **When:** Latent (a compromised source copy chosen as catch-up source, or an owner body that names a `_repl*` table). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## H3. A job larger than one entry strands its committed chunks off every shard

**Severity:** High. **Role:** Architect. **When:** Live (a job over `REPL_ENTRY_DOCS` items or `REPL_ENTRY_BYTES`, whose later chunk fails). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** [scale.md — write path](../scale.md#write-path) step 1 ("One entry on the commit set … the `_layout_item` upserts and deletes"). Code: `Layout::write`, `commit_chunks`, `rebuild_queue` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::split_bytes` in [body.rs](../../../../crates/surrealastic/src/body.rs); `project` and `run_job` in [project.rs](../../../../crates/venus-graph/src/project.rs) and [jobs.rs](../../../../crates/venus-graph/src/jobs.rs).

**Affects.** Items of the committed chunks are absent from word search until a refill or a takeover replay that never comes; if a statement-boundary cut fell inside one document, that document is deleted from the graph between the chunks.

**Flow.**

1. `project` builds one body for 300 documents; `commit_chunks` emits two entries (256 items, 44 items), or `split_bytes` cuts a 4 MiB body between one document's `DELETE page` and its `UPSERT`.
2. Chunk 1 (lsn 10) acks: `_layout_item` rows, `_layout_commit:10`, and part of the graph statements land.
3. Chunk 2 fails: `Layout::write` returns `Err` before `fan_out`, so no shard hears of lsn 10. `run_job` leaves the job pending (or `failed` on `key collision`).
4. The next successful write fans out only its own commit and moves the cursor past 10; `lag()` reports 0; `rebuild_queue` at takeover starts after the cursor.

**Fix.** Follows [D3](#d3-is-a-job-larger-than-one-entry-one-unit), taken. A committed chunk stands on its own. The job is not one unit that fans out only at the end.

1. `Layout::write` fans out each chunk's items as soon as that chunk commits. A failure on a later chunk leaves the shards behind, not missing the earlier chunk.
2. `Body::split_bytes` cuts only at document boundaries, so one document's `DELETE` and `UPSERT` stay in the same chunk. Pre-validate the whole job (key collision, document ids) before the first chunk.
3. **Test:** 300 items with `REPL_ENTRY_DOCS = 256`. `RejectBodyAlways` on the second commit-set entry. The shards hold the first 256 items.

**Trade-offs.** Search may sit one chunk behind the graph until the next chunk commits. `Layout::write` interleaves the chunk loop and the fan-out.

**Decision:** [D3](#d3-is-a-job-larger-than-one-entry-one-unit) taken.

---

## H4. One gated socket per node serialises every wiki's writes and reads

**Severity:** High. **Role:** Performance. **When:** Live (throughput bound and cross-wiki interference from the first day; the timeout consequences need a busy node). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** [scale.md — protocol](../scale.md#protocol) ("One connection per node per process, requests multiplexed"), [scale.md — roles](../scale.md#roles) ("Write throughput grows with wikis"). Code: `Conn` and every query function in [link.rs](../../../../crates/surrealastic/src/link.rs) (`apply`, `ensure`, `run_body`, `log_fences`, `query_json`, `query_json_last`, `exec`, `raw`), `Cluster::conn` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs), `Router::spawn_query`, `read_set`, `stop_read`, `drop_node` in [router.rs](../../../../crates/surrealastic/src/router.rs), `read_commits`, `ItemPages::next`, `build_copy` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `LaneCopy::send` in [writer.rs](../../../../crates/surrealastic/src/writer.rs). The count-bounded batch is [scale-audit H3](./scale-audit-pass1.md#h3-catch-up-reads-a-whole-batch-of-bodies-through-the-live-socket); this issue is the socket itself.

**Affects.** Throughput to a node from one process is one query at a time regardless of wiki count. A refill page write or a catch-up read for one wiki delays every other wiki's live entry and `@@` read to that node. With 64 shards on 3 nodes each node holds about 43 shard copies; `read_layout` starts 64 reads that queue on the node's gate under the same 2 s budget.

**Flow.**

1. Every query holds `conn.gate` across its await, because each script starts with `USE NS … DB …` (per-connection session state). All writers and the router in a process share one `Conn` per node.
2. A refill for wiki A writes page after page through `run_body` on search node 1's gate; a catch-up for wiki B reads 500-entry batches on graph node 0's gate.
3. Wiki C's `@@` read for a shard on node 1 queues behind that write; after 2 s `read_set` calls `stop_read` → `eject(node)` and `drop_node` → `Cluster::disconnect`, which drops the socket every wiki's writer lanes use for that node.
4. A live write queued behind a slow query for over 8 s fails inside `LaneCopy::send` before it has been sent, detaching an apply task that still commits later: the input to C1.

**Fix.** Follows [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket), taken. A few sockets per node, split by job. Not one socket per database.

1. Live entries stay alone on the gated socket. Move catch-up range reads, `_layout_commit` and `_layout_item` pages, refill `run_body` writes, retention, the row verify, and router reads onto `maint_conns`.
2. A small per-node pool carries that maintenance traffic. State the per-node throughput bound in scale.md. Do not key a live `Conn` by (node, database).
3. Start the lane's 8 s timeout when the query is sent, after the gate, not when the job is dequeued.
4. On a read timeout, eject the node for routing only. Do not disconnect the socket the writer lanes use.
5. **Test:** hold node 1's maintenance socket with a 2 s `run_body` for one set while `router.read_set` runs on another set with a 300 ms timeout. The read completes, and `cluster.dials()` for the live socket does not change.

**Trade-offs.** One more dial per node for the maintenance pool. Connections stay bounded per node. A read timeout no longer drops the socket a live entry is waiting on.

**Decision:** [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) taken.

---

## H5. A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever

**Severity:** High. **Role:** Security. **When:** Latent (one corrupted or hostile copy in the read set, any copy). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## H6. `entries_from_log` turns a body it cannot parse into an empty body and replays it

**Severity:** High. **Role:** Security. **When:** Latent (a `_repl_log` row whose `body` is missing, not an object, or mangled by the Display fallback parser). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** Code: `entries_from_log` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `Body::from_logged` in [body.rs](../../../../crates/surrealastic/src/body.rs), `link::query_json`, `surreal_display_json`, `Disp::parse_string` in [link.rs](../../../../crates/surrealastic/src/link.rs). The sibling paths `item_from` and `ItemPages::next` propagate the error; only this one swallows it.

**Affects.** A copy reports a position whose data change never happened, and every later takeover treats it as current.

**Flow.**

1. `catch_up` and `repair_refused` read rows through `query_json`, which falls back to `surreal_display_json` (a hand-written parser of SurrealDB `Display` text that does not handle escaped quotes) when `surrealdb::value::from_value` fails.
2. `entries_from_log`: `Body::from_logged(value).ok().unwrap_or_default()` drops the parse error; the entry keeps its lsn, fence, and tag with zero statements.
3. `link::apply` passes `accept_sql("")`; the target writes the log row with `body: {statements: [], params: {}}` and advances `applied_lsn`.
4. `verify_rows` samples only the first 50 rows per table, so it may never notice.

**Fix.**

1. Make a `from_logged` failure skip the row and fail the job (`anyhow::bail!("logged body at lsn {lsn} does not parse")`), as `ItemPages::next` already does.
2. For rows that carry bodies, drop the Display fallback (re-read with `from_value`, or a typed `take`), or make `Disp::parse_string` honour `\'` and `\"` and refuse on a leftover.
3. **Test:** unit: `entries_from_log(&json!([{"id":"_repl_log:5","fence":1,"tag":"t","body":"garbage"}]), 1)` returns no entry (today one entry with an empty body). Integration: after a catch-up over such a row the target's `_repl_log:5.body` is not `{statements: []}`.

**Trade-offs.** A copy with one corrupt log row becomes `refused` and is rebuilt instead of silently advancing; that is the correct outcome.

---

## M1. `ack = 0` acks a write with nothing committed; `shard_count = 0` panics

**Severity:** Medium. **Role:** Security. **When:** Latent (an operator edit, a restore, or the public `Cluster::upsert_set` / `upsert_layout`; Venus's own writers always write `ack ≥ 1`). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** Code: `Writer::write` (`committed.len() >= ack as usize` with `ack = set.row.ack`), `Writer::refresh_policy` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::load_set`, the DDL, `upsert_layout` in [store.rs](../../../../crates/surrealastic/src/store.rs); `shard_for`, `Layout::open`, `Layout::read` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `load_set` reads `ack: i32` with no range check and the DDL has no `CHECK` on `ack`, `copies`, or `shard_count`.
2. With `ack = 0` the first reply of any kind ends the wait and `Ok(lsn)` is returned with nothing committed; `run_job` then deletes the `graph_jobs` row. With `ack < 0` the cast wraps to a huge `usize` and every write waits forever.
3. `shard_for` is `key.rem_euclid(shard_count as i64)`: `shard_count = 0` panics on every `Layout::open`, `fan_out`, and `read`.

**Fix.**

1. `load_set` / `upsert_set`: refuse `ack < 1 || ack > copies.max(1)`; `load_layout` / `upsert_layout`: refuse `shard_count < 1` (and `shard_count_next < 1` when set), naming the row.
2. `CHECK (ack BETWEEN 1 AND copies)` and `CHECK (shard_count > 0)` in the DDL.
3. **Test:** `UPDATE repl_set SET ack = 0`, write with `RejectBodyAlways` on every copy; assert `Err` (today `Ok`). `UPDATE layout_db SET shard_count = 0`; assert `Layout::open` returns `Err` (today a panic).

**Trade-offs.** A set that ran with a bad row stops writing until the row is fixed; better than a false `Ok`.

---

## M2. Retention scans and trims under a 400 ms cap, inline on the write path; the age cut is a field scan

**Severity:** Medium. **Role:** Performance. **When:** Latent (a trim of more than a few thousand rows: the first retain after every restart of a long-running set; a log long enough that `WHERE at < …` exceeds 400 ms). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** [scale.md — the log](../scale.md#the-log) ("`WHERE lsn > $x` on a field scans the table … Both are refused"), [scale.md — log retention](../scale.md#log-retention). Code: `Mover::retain`, `Mover::aged_through`, `Mover::note_written`, `Mover::finish` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Cluster::maint_raw` and `maint_json` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs) (`PROBE_DIAL` bound); `Writer::load_set` (`trimmed: 0` on every claim).

**Flow.**

1. A set with 800k applied entries restarts its writer; `SetRt.trimmed = 0`. The claim's `retain_scheduled` issues `DELETE _repl_log:..={floor-1}` per copy through `maint_raw`; the server needs seconds, the client times out at 400 ms and drops the socket; `deleted = 0`; `trimmed` stays 0. Every later retain re-issues the same range.
2. Every 500 committed entries `note_written` runs `retain` inline on the write path: `aged_through` sends `SELECT VALUE id FROM _repl_log WHERE at < time::now() - … ORDER BY id DESC LIMIT 1` to each copy serially. `_repl_log` has no index on `at`, so on a busy set the statement examines the whole table and returns nothing; past a few tens of thousands of rows it exceeds 400 ms, so the 24 h limit is never enforced and the scan is repeated.
3. `verify_rows`' `count()` on a large table exceeds the same bound and the comparison is skipped every tick.

**Fix.**

1. Trim in bounded ranges (`DELETE _repl_log:{from}..={to}` of at most `REPL_CATCHUP_BATCH` rows per statement, looping and recording progress per range) on a socket without the probe cap.
2. Derive the age cut without a scan: `at` is monotone in lsn, so point-read `at` at `trimmed + 1` (and binary-search with a few point reads when it is old), or keep an lsn → time ladder in `SetRt`.
3. Spawn retention from `note_written` and `finish` (one in flight per set, coalesced), never inline on the write path.
4. **Test:** seed 200k `_repl_log` rows, `retain_log = true`, call `writer.retain(set)`: today it returns after 400 ms per copy with `aged = 0` and `maint_dials()` grows; after, it returns in under 20 ms and no statement contains `WHERE at <`. `slow_maintenance(node, 600 ms)` then two `retain` calls: the second must not re-send the same range.

**Trade-offs.** Ranged deletes cost more round trips on a large backlog.

---

## M3. A shard entry every copy refuses blocks that shard's queue forever

**Severity:** Medium. **Role:** Architect. **When:** Latent (a shard body the search schema rejects on every copy: a field type or `ASSERT` added by `define_on`, or a rid `type::record` cannot parse). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## M4. Repairs have no retry, and `refused_again` is never repaired or replaced

**Severity:** Medium. **Role:** Architect. **When:** Live for the first part (any transient failure during a repair); Latent for the dead state (a second refusal of the same entry after a rebuild). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## M5. The guarded-write reply echoes every row and is formatted and lowercased three times

**Severity:** Medium. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** Code: `link::apply`, `parse_reply`, `reply_from_text`, `status_word` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Body::upsert`, `insert_relation`, `statement` in [body.rs](../../../../crates/surrealastic/src/body.rs); `LaneCopy::send` in [writer.rs](../../../../crates/surrealastic/src/writer.rs). Extends [scale-audit L6](./scale-audit-pass1.md#l6-every-entry-is-serialised-several-times-per-send) (the request side).

**Flow.**

1. The builder emits `UPSERT … CONTENT $p` and `RELATE … CONTENT $p` with no `RETURN` clause; SurrealDB 2.x returns the written record for each, so one guarded write's response carries every row the body wrote, with their bodies: two to three times the request's parameter bytes.
2. `parse_reply` takes each result as a `surrealdb::Value` and calls `value.to_string()` on it (Display text, a fresh `String` the size of the row) only to compare with `"NONE"`.
3. For every non-`NONE` result `status_word` lowercases the whole text (a second full copy) before `find("status")`.
4. At the 4 MiB entry cap that is about 10 MB of reply and 30 MB of string churn per copy per write, on the writer's runtime threads, for every graph and shard copy that received the entry.

**Fix.**

1. Append `RETURN NONE` in the builder (`Body::upsert`, `insert_relation`, and `statement` for writes), after confirming on 2.7.0 that it is accepted after `CONTENT` and that the per-statement result is then `NONE`.
2. In `parse_reply`, test `matches!(value, surrealdb::Value::None)` before formatting, and skip array results outright.
3. In `status_word`, find `"status"` case-sensitively (the reply text comes from our own script).
4. **Test:** a unit test that `Body::upsert(...).sql()` ends with `RETURN NONE;` and passes `accept_sql`; a live comparison of the response length with and without it.

**Trade-offs.** Nothing is lost: the body rule already requires explicit ids, so no generated ids need to come back.

---

## M6. The position sweep fires `NOTIFY repl_map` for every moved copy; every process reloads the whole map

**Severity:** Medium. **Role:** Performance. **When:** Live (any busy writer with the default `REPL_SWEEP_MS`; this is the steady-state trigger behind [third-node H1](./third-node-issues.md#h1-place_all-storms-postgres-on-every-notify-repl_map-and-stalls-on-serial-drops), which needs a failure). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** [scale.md — constraints](../scale.md#constraints) 5 (Postgres is written when "a node or copy changes state"). Code: `Writer::sweep_positions_except` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::set_copy_position` and the statement-level triggers in [store.rs](../../../../crates/surrealastic/src/store.rs); `run_map_watch` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); `spawn_reload`, `refresh`, `load_map` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Flow.**

1. Every `REPL_SWEEP_MS` the sweep stores each moved copy's position with `set_copy_position`; `repl_copy_notify` is `AFTER UPDATE … FOR EACH STATEMENT` with no row filter, so each position write sends `NOTIFY repl_map`, although `applied_lsn` is a cache.
2. The process's listener re-reads `repl_node`; the router runs `load_map`: three queries over the whole `repl_set`, `repl_copy`, and `layout_db`, then rebuilds the map; every layout runs `place_all` (third-node H1).
3. A 64-shard layout at a few writes per second moves about 130 copies per sweep: 130 notices per 30 s per layout, each costing several queries somewhere in the process, for a map that did not change in any way these readers use.
4. The notices share the default `PgPool` (sqlx default 10 connections) with `renew_lease`; a burst can hold every connection, and a renew that waits past the 10 s lease stops the writer.

**Fix.**

1. Make the `repl_copy` trigger row-level with `WHEN (OLD.state IS DISTINCT FROM NEW.state OR OLD.database IS DISTINCT FROM NEW.database OR OLD.reason IS DISTINCT FROM NEW.reason)` (analogous conditions on the other tables), so position writes never notify.
2. Debounce in `run_map_watch` (drain for 200 ms, read once); let `refresh` skip when the snapshot fingerprint (`store::copy_fingerprint`) is unchanged.
3. Size the pool (`PgPoolOptions`: `acquire_timeout` under a third of the lease, enough connections for a reload burst) or give leases their own small pool.
4. Batch the sweep's writes into one `UPDATE … FROM unnest(...)` per set.
5. **Test:** monitor harness with `sweep = 1 s`: write 20 entries, sleep 3 s, assert `cluster.node_loads()` stays under 10 (today it grows by at least the moved copies per sweep).

**Trade-offs.** Row-level triggers fire per changed row (state changes are rare); the debounce adds up to 200 ms to map propagation, inside the 30 s tolerance.

---

## M7. `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down

**Severity:** Medium. **Role:** Architect. **When:** Latent (a commit copy that misses the 400 ms maintenance bound at open, a `wait_through` 10 s miss, or any `refill_one` error during open). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## M8. A truncated export is accepted as a complete dump

**Severity:** Medium. **Role:** Architect. **When:** Latent (the source node or a proxy closes the TCP connection mid-export). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** [scale.md — snapshot](../scale.md#snapshot) step 2. Code: `Request::exchange` (a plain-TCP EOF is a normal end; `UnexpectedEof` is tolerated), `Request::recv_dump` (status 200 with any body length is a dump) in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. `GET /export` is HTTP/1.0 close-delimited; the source dies mid-body, the connection gets a FIN, `io::copy` returns `Ok`, and `recv_dump` returns the partial file with status 200.
2. The import succeeds (a valid SurrealQL prefix); `_repl:state` is set to `L0`; catch-up replays `L0 + 1`.
3. The copy claims `(L0, fence)` but lacks the rows from the tail of the export. Takeover's checks pass; only `verify_rows` could notice, and (M2) it may not run.

**Fix.**

1. Verify the import before the switch: per-table `count()` on the source at `L0` versus the built database, or a sentinel line at the end of the export that the client requires.
2. **Test:** a `TcpListener` that sends half of the body then closes; assert `export` errors (today `Ok`).

**Trade-offs.** One read per table on the source per rebuild; the export is not a snapshot, so the count must be taken as of `L0` or compared after catch-up.

---

## M9. Reads after a database switch fail as statement errors instead of failing over

**Severity:** Medium. **Role:** Architect. **When:** Latent (a read that picks the switched copy during the map-reload window: tens of ms normally, up to `REPL_MAP_RELOAD_MS` while the listener reconnects). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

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

---

## M10. Every write costs every shard a transaction, cursor-only for shards without items

**Severity:** Medium. **Role:** Performance. **When:** Latent (`shard_count ≥ 8`; 64 shards means 128 transactions and 128 log rows per write, twice during a split). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

**Where:** [scale.md — write path](../scale.md#write-path) step 3 ("Every shard gets an entry for that commit, including a shard with no items"). Code: `Inner::fan_out`, `apply_in_order`, `apply_group`, `shard_body` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `fan_out` spawns `apply_in_order` for every shard, including those whose group is empty.
2. `apply_group` packs `[]` into one `shard_body(&[], commit, fence, true)` (an `UPSERT _layout:cursor`) and sends it through `Writer::write`: a full guarded transaction per copy and a `_repl_log` row per copy.
3. Latency is parallel, but server work is not: 64 entries × 2 copies per write, each with the `Writer::write` bookkeeping, and each shard's log grows by a row per write regardless of items (which feeds the retention scan of M2).

**Fix.**

1. Advance a shard's cursor only when it has items, or piggyback: keep a per-shard "cursor due" and send the cursor-only entry at most every N commits; `lag` and `cached_lag` treat a shard with no pending items as at head.
2. For `min_commit` reads, pass the set of shards that received items in `(cursor, min_commit]` (known from `_layout_commit`) and treat the others as caught up.
3. **Test:** `shard_count = 8`, one `layout.write` with one item: `cluster.sends()` is `8 × copies + commit copies` today; after, at most `2 × copies + commit copies`; `read(…, Some(commit))` lists no untouched shard as `behind`.

**Trade-offs.** Changes when a shard's cursor moves, which the design treats as the projection clock; `behind` for `min_commit` becomes conditional on pending items. This is a design change and should be raised with the split step (plan step 15), which is where shard count first grows.

---

## L1. Small hardening gaps

**Severity:** Low. **Role:** Security. **When:** Latent. **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

- **`https://` dialed as plaintext.** `link::dial` treats only `wss://` as TLS and strips every other scheme before `Surreal::new::<Ws>`, while `http::Request::new` uses rustls for `https://`. The same node URL takes two transports. It fails closed against a TLS port, but it should be a refusal. Fix: map `https://` to `Wss`, or refuse unknown schemes.
- **A shared `VENUS_GRAPH_HOLDER`.** `holder_name` returns the configured name verbatim and `claim_lease` treats the same holder as a renewal; two processes with one configured name both hold one fence and are both "the writer" (monitor review H2 fixed the pid case; the configured case is unenforced). Fix: append a per-process nonce even when configured.
- **No snapshot deadline.** `http::Request::exchange` has a 120 s per-read timeout only; a peer that trickles one byte per 119 s holds the copy lock, a build slot, and a blocking thread without end. Fix: a `SNAPSHOT_DEADLINE` around export and import.
- **A Postgres error after the entry is issued.** `Writer::write`'s `lags` loop propagates a failed `set_copy_state` with `?`, so the caller gets `Err` and `unsettle` drops while copies may still commit; the job is re-run at a new lsn. Fix: log and continue, as the `mark_lagging` branch in the same function does.

---

## L2. `Cluster::ensure` recreates the old database name after every switch

**Severity:** Low. **Role:** Architect. **When:** Latent (any copy rebuilt into a `__f{fence}` database). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

`Cluster::ensure` runs `link::ensure` on `repl_set.database`, not the database a copy serves; `ensure_one` calls it at every `Layout::open`. After a copy switched to `ws_1_0__1__f7` and the old `ws_1_0` was dropped, the next open re-creates `ws_1_0` as an empty shell with a state row at 0. `built_databases` never lists the set's own name, so nothing removes it. **Fix:** pass each copy's `copy.database` to `Cluster::ensure`. **Test:** rebuild a copy, drop its old database, reopen; `INFO FOR NS` must not list the old name.

---

## L3. The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets

**Severity:** Low. **Role:** Performance. **When:** Live (default `REPL_VERIFY_MS`; cost grows with tables, row size, and shard count). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

`Inner::verify_all` runs inline on the probe task after `probe_all`, so no probe tick happens while it runs; per set it reads `INFO FOR DB`, then per copy two `_repl:state` reads, then per table two `maint_raw` calls whose 50 rows (with heading bodies) are formatted to `String` and compared, under the 400 ms bound. A busy set moves between the before and after reads and the check is dropped. **Fix:** move `verify_all` to its own task; compare a server-side digest (`id`, `indexed_sha`, `string::len(body)`, `body_hash`, folded into one hash per table) and read full rows only after a mismatch; skip a set whose position moved since the last tick before any table read. **Test:** monitor harness with `verify = 1 s` and 50 headings × 10 KB bodies; count bytes read before and after.

---

## L4. `query_json` makes three copies of every result set; items are cloned about eight times before the first send

**Severity:** Low. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

`link::query_json` formats each result with `value.to_string()` to compare with `"NONE"`, then clones the `Value` for `from_value`; `entries_from_log` clones the row array again; the router converts the `Value` back to a `String` and venus-graph parses it again. On the layout side `commit_chunks`, `push_item`, `push_manifest`, `group_items`, `apply_in_order`, `drain_queue`, `pack_items`, and `Body::append` each clone item bodies, and `item_bytes` measures an item by serialising it to JSON. **Fix:** test `matches!(value, Value::None)` before formatting and convert by value; iterate `&rows`; return `serde_json::Value` from `Router::read_set`; pass items by value (`Vec<Item>` through `commit_chunks`, `group_items`, `pack_items`, `shard_body`) and cache the byte length in `Body` with a no-alloc estimator. Extends [scale-audit H5](./scale-audit-pass1.md#h5-commit-chunking-is-quadratic-in-items-and-statements).

---

## L5. Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry

**Severity:** Low. **Role:** Performance. **When:** Latent (a node that drops packets without a reset: crash, pause, partition). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

`link::cached` releases its lock before dialing, so every concurrent miss dials and signs in; `link::dial` has no connect or signin timeout; `LaneCopy::catch_up`, `fences_through`, `answers`, and `rederive_head` await `cluster.conn` unbounded. A node that drops packets makes each send wait 8 s, the lane is serial, so the entries queued behind the first fail one by one; while a catch-up is hung on its dial the copy is `catching`, so `Writer::write` keeps it as a target and the lane's channel grows with every write. **Fix:** wrap connect and signin in `tokio::time::timeout(PROBE_DIAL)` inside `cached`, single-flight the dial per node, keep a negative cache for one probe interval, and cap a catching copy's queue at `lag_entries` with overflow to `lagging`. **Test:** point one copy's url at a non-routable address, start a catch-up and five writes: today each takes 8 s and `cluster.dials()` grows per send.

---

## L6. A refill reads every `_layout_item` row with its body and discards `shard_count − 1` of them

**Severity:** Low. **Role:** Performance. **When:** Latent (a large wiki: any shard refill, or a split that fills c new sets). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

`ItemPages::next` pages `SELECT item, tag, rids, body, commit … FROM _layout_item:{key}.. LIMIT 500` and `build_copy` keeps `fill.holds(key)`. For a 32 → 64 split each of the 32 new sets pulls the full item table, bodies included, to keep one sixty-fourth. **Fix:** a two-phase read: page `SELECT VALUE id FROM _layout_item` only, pick this shard's keys, then fetch bodies for those keys in batches; read through the maintenance socket. **Test:** seed 20k `_layout_item` rows with 2 KB bodies, refill shard 1; under `fault` no statement may return a `body` for an even key.

---

## L7. Small database and polling costs

**Severity:** Low. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

- No index on `repl_copy(node_id)`: the monitor's per-tick `node_database` and `drained_nodes` scan the table; `live_database` in every snapshot does too. Fix: `CREATE INDEX IF NOT EXISTS repl_copy_node ON repl_copy (node_id)`, one query per tick for all nodes.
- `store::migrate` re-runs `DROP CONSTRAINT … ADD CONSTRAINT` at every `Cluster::connect` under an `ACCESS EXCLUSIVE` lock. Fix: add a constraint only when missing.
- `Writer::catch_up_copy` polls `is_catching` every 20 ms for the length of a catch-up; the pump wakes every 200 ms when idle; `wait_through` sleeps 50 ms. Fix: store the running job's `done_rx` in `CopyRt`; a `Notify` for the pump.
- `link::tls_config` reads and parses the CA file and builds a `ClientConfig` on every dial, with blocking `std::fs` on the runtime. Fix: build it once per `Cluster`.
- `Layout::read` walks shards serially with the full timeout each (the router's `read_layout` is parallel); `Layout::open` attaches and ensures every shard set serially; `probe_set` with `commit_trimmed > 0` re-reads set and copies from Postgres and TCP-probes each copy for every shard on every tick. Fix: `JoinSet` for `read_shard`; `buffer_unordered(8)` for attach; consult the remembered cursors before the live read.
- `search_sql` projects two `type::thing(...)` lookups per matched row before `LIMIT`, and `hydrate` overwrites both fields anyway; a hydrate that answers `behind` is treated as "no graph copy answered" and the hits are marked `unverified`. Fix: drop the two projections and batch-read `page` rows only in the `unverified` path; propagate `behind` as an error.

---

## L8. Design rules with no code

**Severity:** Low. **Role:** Architect. **When:** Live (planned steps). **Status:** Open. [Back to summary](#search-cluster-review-skilled-scalemd-against-the-code)

The split trigger (2 GB, 500k headings, p95), the split and epoch rebuild, nightly backups, the log archive, and the trim of graph logs are plan steps 14–15 and absent; `Config` carries `p95_target`, `backup_at`, and `archive_url` unused, and nothing writes `shard_count_next`. The unbounded graph log is what makes the whole-log reads (graph-copies H1 and M1) scale with history. `journal.rs` (a writer-local segment log used only by `journal_bench`) contradicts "the writer process holds no data" and should be removed or feature-gated until [recover.md step 6](./recover.md#6-journal-storage) decides. **Fix:** mark the rules as planned steps in scale.md; gate `journal.rs`.

---

## Coverage map

scale.md has no test scenarios of its own; its rules are tested through the plan's steps. What this review found about them:

| Plan evidence | What it proves | Gap relevant here |
| --- | --- | --- |
| Step 6 `Entry limit` (300 small docs → 2 entries) | Chunking by item count | A later chunk's failure is not exercised (H3); the cut at statement boundaries inside one document is not asserted |
| Step 10 `Atomic`, `Already`, `Fenced` | The guard's replies on a direct send | No test sends a *different* body at an lsn a copy already holds (C1) |
| Step 10 catch-up tests | Replay from a source copy's log | No test plants a corrupt or reserved-table body in the source log (H2, H6) |
| Step 10 `rows_that_differ_are_found_and_rebuilt` | `verify_rows` finds an edited row | No test gives the reference a hostile table list (H1); no test on a large set under the 400 ms bound (M2, L3) |
| Step 11 `Sweep` | A moved position is stored | Not that position writes stay off the notify path (M6) |
| Step 12 `Restart in delay`, `Draining` | Copies move after the delay | No test for a copy that reports a huge fence (H5), `ack = 0` (M1), or a shard entry every copy refuses (M3) |

## Doc updates

Taken with D1–D4, still to land in scale.md when those fixes are written:

- [scale.md — guarded write](../scale.md#guarded-write): the `already` branch compares a body digest; `_repl_log` gains that field (C1, D2 taken).
- [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack): a transport miss on a sent lane is an unknown outcome. The lsn stays occupied and the same body is resent until ack. The head is not rolled back (D1 taken).
- [scale.md — write path](../scale.md#write-path): each commit chunk fans out when it commits, and chunks split at document boundaries (D3 taken). A shard entry every copy refuses is parked and reported only once D6 is taken.
- [scale.md — protocol](../scale.md#protocol): "requests multiplexed" becomes "live entries alone on the gated socket; maintenance traffic on a per-node pool; a per-node throughput bound" (D4 taken).
- [scale.md — Postgres tables](../scale.md#postgres-tables): `ack BETWEEN 1 AND copies`, `shard_count > 0` constraints; the fence raise is bounded (H5, M1).
- [scale.md — refused body](../scale.md#refused-body): repairs retry with backoff; `refused_again` copies are replaced after the delay (M4).

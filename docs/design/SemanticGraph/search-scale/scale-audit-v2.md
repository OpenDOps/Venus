# Scale review (v2)

> **Merged (2026-12-05).** This file's findings are merged into [scale-audit.md](./scale-audit.md), which is the record to work from. This file stays as the record of its own run; its old ids map to the merged ids through the [merged issue index](./scale-audit.md#merged-issue-index).


This review checks [scale.md](../scale.md) and its shipped subplans ([plan.md](./plan.md) steps 1–13, [recover.md](./recover.md), [divergence.md](./divergence.md)) against their implementation in `crates/surrealastic` and `crates/venus-graph` (2026-12-05, branch `sg-search-cluster` including the uncommitted step 11–13 work) using `design-code-review-v2`.

**Scope.** Steps 1–13 are shipped. Step 14 (archive, nightly export, point-in-time restore, `rebuild` from backup) and step 15 (split, epoch rebuild, trigger) are not started and are not reviewed as bugs; where live code has a seam for them (`shard_count_next` dual apply, `trim_graph`, `flip_epoch`, `REPL_ARCHIVE_URL`) only what runs today is judged. `serve` consuming `graph_jobs` rows without reading markdown is by design (the extraction board is next).

**Method.** Three isolated read-only role passes (architect, security lens, senior developer), each briefed with the domain profile and rule inventory but no hypotheses; every finding re-read in source by the parent; cross-role chains synthesised; 18 edge-case experiments written as scratch tests, run against the `graph` profile, and removed (the three source files that carried in-module scratch tests were restored to their recorded byte sizes and the working-tree diff hash re-checked). The repo's own test suites were **not** run. Rechecked and found clean: the guarded script and its bound parameters, lane ordering and one entry in flight per copy, the occupied-lsn and hole paths for genuine rejections, the refused ladder for live writes, fence-first takeover and reference choice, snapshot slot / `L0` / import / lease-fenced switch, catch-up prefix checks, refill paging by key, placement rules and id reuse, the monitor lease guard, router eligibility / hedge / failover / RAII, the position sweep, lease claim and renew, `accept_sql`'s five refusals, parameterised Postgres, Venus input validation (`doc_id`, `literal()`, `accepted_rid`), `fault` feature gating, and no secrets in error text. **Blind run:** the sibling review and issue files in this folder were not read.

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

Code is referenced by file and function name, because line numbers move. **Live** issues happen under current defaults; **Latent** issues name their precondition.

**Progress (2026-12-05).** Open: C1, H1–H7, M1–M11, L1–L8. Open decisions: D1–D2. Verification experiments: 15 confirmed, 1 disproved, 2 blocked.

## Domain context profile

| Dimension | Derived from doc & code |
| --- | --- |
| **System archetype** | A library (`surrealastic`) embedded in the `venus-graph` process that turns stock SurrealDB servers into a fenced, log-replicated, rendezvous-placed cluster, with Postgres as an off-data-path control plane. Four in-process roles: Writer (lease `writer:{ws}`, lsn issue, per-copy lanes, catch-up, snapshot, repairs, retention, placement), Layout (commit set plus shard sets, apply queue, pump, refill, probe loop, node watch), Router (read path), Monitor (lease `monitor`, node state). Venus is the owner: bodies, items, `Owner` hooks. |
| **Unit of work & scarce resources** | One job → `Layout::write` → one commit-set entry plus one entry per shard (each ≤ 256 items / 4 MiB; every item body is stored three times on a graph copy: `_repl_log.body`, `_layout_commit.items`, `_layout_item.body`). One read → per-shard query (hedge or failover) plus one hydrate read. Scarce: RocksDB disk (1 GB container cap, 64 MB block cache), process memory, one WebSocket per node per process, Postgres pool, 2 build slots per node, the two leases. Grows: graph `_repl_log` (untrimmed in `serve` until step 14, by design), `_layout_commit`, the in-memory shard queue, the SDK's 64 MiB inbound WebSocket message cap (a hard limit the design never names). |
| **Trust boundaries & actors** | Venus → `Layout::write` / `Writer::write` (`Item`, `Body`; `rids` unvalidated in the crate); operator env → `Config::from_env` (zero and garbage accepted); Postgres map rows (`repl_node.url`, `repl_set.namespace/database/copies/ack`, `layout_db.shard_count`, no CHECK constraints); SurrealDB replies and error text, classified by substring (`guard::classify`, `link::{transient_message, resource_message}`, `router::fail_kind`, `monitor::probe_node`) and parsed by a custom display parser; HTTP export/import on a hand-written client; the sidecar's `graph_jobs` rows; user `@@` text interpolated into a string literal. |
| **Dev-vs-production delta** | Loopback `IP:port` URLs and node ids `0,1,2,4,5` seeded on every `serve`; zone = node id; plaintext in dev vs `wss://` in production; one workspace; everything on one host hides the shared-connection and request-latency costs; `docker pause` stands for a black-holed peer; Postgres clock for `lease_until` and `state_at`, local clock for the lease check. |
| **Stateful entities & knobs** | `repl_copy.state` (joining, in_sync, lagging, refused, failed with a reason), `repl_node.state` (up, suspect, down, draining, removed), per-shard `Pending` queue, `_layout:cursor`, snapshot stages, build slots, leases with `raise_fence`, `graph_jobs`, router map and 5 s ejections, retention pins. Knobs: lease 10 s / renew 3 s, `REPL_ENTRY_DOCS` 256, `REPL_ENTRY_BYTES` 4 MiB, `REPL_LAG_MAX` 64 / 1 s, `REPL_CATCHUP_BATCH` 500, `REPL_LOG_RETAIN` 1M / 24 h, `REPL_LOG_ALERT` 5M, `REPL_VERIFY_MS` 30 s, `REPL_PROBE_MS` 1 s, `REPL_DOWN_MS` 10 s, `REPL_SWEEP_MS` 30 s, `REPL_REALLOCATE_DELAY_MS` 60 s, `REPL_MAX_BUILDS_PER_NODE` 2, `SEARCH_SHARD_TIMEOUT_MS` 2 s, `SEARCH_HYDRATE_MS` 100, `GRAPH_COPIES` 1 or 3; code constants `PROBE_DIAL` 400 ms, `SOURCE_WAIT` 8 s, `IO_TIMEOUT` 120 s per read. |

## Decisions

Decisions to make before implementing the fixes that depend on them. All open decisions list the recommended option first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) | When a graph majority reads empty at a claim and the one copy that still holds history is silent, keep it or let the normal divergent-copy rule rebuild it from the empty reference? | Quarantine the survivor for the operator (recommended) · Keep today's behaviour and document it | [C1](#c1-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference) | Open |
| [D2](#d2-trim-the-commit-queue-on-graph-sets-before-step-14) | Trim `_layout_commit` on a graph commit set before step 14 archives `_repl_log`? | Trim by its own floor now (recommended) · Keep both until step 14 and fix the doc | [M1](#m1-the-commit-queue-is-never-trimmed-on-a-graph-commit-set) | Open |

### D1. Keep or rebuild a silent survivor of a wiped majority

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

**Impact.** Safety over automatic recovery for a rare double fault; no change to the quorum rule, the fence rule, or the live write path. Step 14's backups make the quarantine less critical but do not remove the case (a restore point older than the lost edges). Unchanged: Divergent copy handling in every other case ([M5](#m5-guard-replies-are-recognised-by-substring-in-any-statement-error) is about recognising the reply, not what to do with it).

### D2. Trim the commit queue on graph sets before step 14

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

Ordered by severity. Role tags: `Architect`, `Security`, `Performance`, `Cross-role`.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference) | Critical | A silent survivor of a wiped graph majority is rebuilt from an empty reference and destroyed | Architect / Data loss | Latent (two graph copies wiped while the third is silent at the claim) | [D1](#d1-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) | Open |
| [H1](#h1-the-health-probe-rejects-hostnames-and-tls-urls) | High | The health probe rejects hostnames and TLS URLs, so every node reads `down` | Cross-role / Deployment | Latent (any `repl_node.url` that is not `IP:port`) | — | Open |
| [H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor) | High | `serve` never reclaims a writer lease and opens layouts before the router and monitor | Architect / Availability | Live | — | Open |
| [H3](#h3-engine-and-io-errors-are-classified-as-body-rejections) | High | Engine and I/O errors are classified as body rejections | Security / Classification | Live (misclassification); Latent (hole on overlapping writes) | — | Open |
| [H4](#h4-whole-log-reads-on-the-claim-and-rebuild-paths) | High | Whole-log reads on the claim and rebuild paths | Cross-role / Scale | Latent (graph log past ~64 MiB) | — | Open |
| [H5](#h5-catch-up-slices-are-bounded-by-count-and-exceed-the-websocket-message-cap) | High | Catch-up slices are bounded by count and exceed the WebSocket message cap | Security / Scale | Latent (slice over 64 MiB) | — | Open |
| [H6](#h6-commit-chunking-past-256-items-costs-about-16-ms-per-item) | High | Commit chunking past 256 items costs about 16 ms per item | Performance / CPU | Latent (jobs over 256 items or 4 MiB) | — | Open |
| [H7](#h7-retention-never-lands-past-the-400-ms-maintenance-bound) | High | Retention never lands past the 400 ms maintenance bound | Cross-role / Scale | Live (a trim range past a few thousand entries) | — | Open |
| [M1](#m1-the-commit-queue-is-never-trimmed-on-a-graph-commit-set) | Medium | The commit queue is never trimmed on a graph commit set | Architect / Drift | Latent (weeks of `serve`) | [D2](#d2-trim-the-commit-queue-on-graph-sets-before-step-14) | Open |
| [M2](#m2-a-multi-chunk-job-that-fails-on-a-later-chunk-strands-its-earlier-chunks) | Medium | A multi-chunk job that fails on a later chunk strands its earlier chunks | Cross-role / Correctness | Latent (job over one chunk, later chunk fails) | — | Open |
| [M3](#m3-copy-state-writes-are-not-lease-guarded) | Medium | Copy-state writes are not lease-guarded and a fenced layout keeps writing | Cross-role / Authority | Live (window after a lease moves) | — | Open |
| [M4](#m4-a-graph_jobs-row-is-stranded-when-its-claimant-dies) | Medium | A `graph_jobs` row is stranded when its claimant dies | Architect / Dead state | Live | — | Open |
| [M5](#m5-guard-replies-are-recognised-by-substring-in-any-statement-error) | Medium | Guard replies are recognised by substring in any statement error | Security / Classification | Latent (error text containing `fenced`, `gap at`, `divergent`) | — | Open |
| [M6](#m6-a-catch-up-refusal-never-enters-the-refused-repair-ladder) | Medium | A catch-up refusal never enters the refused repair ladder | Architect / Dead state | Latent (schema drift while a copy was down) | — | Open |
| [M7](#m7-malformed-persisted-rows-are-handled-asymmetrically) | Medium | Malformed persisted rows are handled asymmetrically | Security / Poisoning | Latent (a malformed stored body) | — | Open |
| [M8](#m8-degenerate-map-rows-ack-nothing-or-panic) | Medium | Degenerate map rows ack nothing or panic | Security / Input | Latent (operator SQL, restored backup) | — | Open |
| [M9](#m9-one-gate-per-node-connection-and-no-dial-or-request-timeout) | Medium | One gate per node connection and no dial or request timeout | Performance / Concurrency | Live (serialisation); Latent (hang) | — | Open |
| [M10](#m10-the-write-path-drains-and-materialises-the-shard-backlog) | Medium | The write path drains and materialises the shard backlog | Performance / Memory | Live after a shard outage; Latent (long outage) | — | Open |
| [M11](#m11-the-snapshot-transport-trusts-its-temp-file-and-a-truncated-import) | Medium | The snapshot transport trusts its temp file and a truncated import | Security / Boundary | Latent (shared host; TLS truncation) | — | Open |
| [L1](#l1-router-error-classification-ejects-nodes-on-link-words) | Low | Router error classification ejects nodes on link words | Security / Classification | Latent (statement error text containing a link word) | — | Open |
| [L2](#l2-the-dev-shape-is-seeded-into-every-deployment) | Low | The dev shape is seeded into every deployment | Architect / Deployment | Latent (production node ids differ) | — | Open |
| [L3](#l3-identifiers-and-http-headers-take-map-rows-unescaped) | Low | Identifiers and HTTP headers take map rows unescaped | Security / Injection | Latent (a `⟩` or CR/LF in a map name) | — | Open |
| [L4](#l4-a-bad-heading-block-id-panics-and-a-repeating-job-error-is-not-known) | Low | A bad heading block id panics and a repeating job error is not known | Cross-role / Input | Latent (non-alphanumeric `block_id`; duplicate block ids) | — | Open |
| [L5](#l5-configuration-knobs-accept-zero-and-cast-silently) | Low | Configuration knobs accept zero and cast silently | Security / Config | Latent (misconfiguration) | — | Open |
| [L6](#l6-small-concurrency-hardening) | Low | Small concurrency hardening | Performance / Concurrency | Live | — | Open |
| [L7](#l7-control-plane-polling-and-notify-amplification) | Low | Control-plane polling and NOTIFY amplification | Performance / Load | Live | — | Open |
| [L8](#l8-api-surface-and-redundant-work) | Low | API surface and redundant work | Security / Hardening | Live | — | Open |

## Fix order

1. **H3.** Reply classification by variant feeds the refused, hole, and rebuild decisions everywhere else; it is local and makes the next fixes observable.
2. **H7, H4, H5.** The log is the one resource the design leaves unbounded until step 14; bounded reads and a trim that lands stop every later repair from failing on size.
3. **H2, M4, L4.** The writer and the job queue must recover on their own after a failover, a crash, or a bad doc; today each needs a restart or SQL.
4. **H1, L3.** Before any non-loopback deployment.
5. **C1 with D1.** Decide, then quarantine; before step 14 gives a backup.
6. **H6.** Before the extraction board's first bulk job.
7. **M3, M2, M5.** Authority and ordering on the write path.
8. **M1 with D2, M6, M7, M8, M9, M10, M11**, then the lows.

---

## C1. A silent survivor of a wiped graph majority is rebuilt from an empty reference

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

**Decision:** [D1. Keep or rebuild a silent survivor of a wiped majority](#d1-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority).

---

## H1. The health probe rejects hostnames and TLS URLs

**Severity:** High. **Role:** Cross-role. **When:** Latent (any `repl_node.url` that is not a bare `IP:port` or `http://IP:port`: a container or DNS name, or the `wss://` form scale.md designs for production). **Status:** Open. [Back to summary](#issues)

**Where:** [Protocol](../scale.md#protocol) ("TLS when a node is on another host") and [Placement](../scale.md#placement) ("Production zone is the host"). Code: `layout::probe` / `node_ready` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); consumers `Inner::probe_urls`, `cursor`, `cursor_answered`, `oldest_commit`, `refill_trimmed`, and `monitor::probe_node`. Related: `link::tls_config` and `link::dial` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Every set on every node: writes, reads, placement, refills.

**Flow.**

1. A node row carries `wss://graph-1:8000` or `http://surreal-search-0:8000`.
2. `probe` strips only `http://` and `https://`, then requires `addr.parse::<SocketAddr>()`; a name or a `ws://` prefix fails before any I/O and returns `false` (E16: microseconds).
3. The monitor counts three misses → `suspect`, then `down` for every node; the layout's `probe_all` does the same and `mark_down` turns every copy `lagging`.
4. `Writer::write` finds no target, the router's `eligible` finds no copy, refills report "no copy to refill": a complete outage while the servers are healthy. `link::dial` and `http::Request::new` accept names and `wss://`, so only the probe is wrong.
5. Two neighbours: `tls_config("")` fails on the default empty `REPL_TLS_CA` (the comment in [config.rs](../../../../crates/surrealastic/src/config.rs) promises web PKI roots), so `wss://` never works without a CA file; and `dial` strips `https://` and dials a plaintext `ws://` to a TLS port instead of refusing.

**Fix.**

1. Make `probe` resolve the host (as `http::exchange_to` does with `TcpStream::connect((host, port))`), strip `ws://`/`wss://`, and speak TLS for the secure forms — or replace the raw TCP probe with `GET /health` through `http::Request`.
2. `tls_config`: an empty path means the default web PKI roots (or fail at `Config::from_env` with a clear message); `dial` refuses `https://` unless it maps to `wss://`.
3. **Test:** unit test in `layout.rs` against a listening socket: `node_ready("localhost:{port}")`, `node_ready("ws://127.0.0.1:{port}")` and the `wss://` form behind the test CA used by `live::tls` all return `true`; `link::dial("https://…")` returns an error naming the downgrade.

**Trade-offs.** A DNS lookup and possibly a TLS handshake per probe tick per node; negligible at 1 s.

---

## H2. Serve never reclaims a writer lease and opens layouts before the router and monitor

**Severity:** High. **Role:** Architect. **When:** Live (two `serve` processes, or any writer that receives a real `fenced` reply or `StoredFence`). **Status:** Open. [Back to summary](#issues)

**Where:** [README — Running `venus-graph serve`](./README.md#running-venus-graph-serve): "The others take a writer lease or `monitor` over within one lease (10 s) after a process stops" and "stands by for … any writer lease that expires". Code: `serve` and `main` in [project.rs](../../../../crates/venus-graph/src/project.rs) / [main.rs](../../../../crates/venus-graph/src/main.rs); `Writer::write` bails "writer stopped" forever once `stopped` is set; `Monitor::run` is the only role that retries its lease.

**Affects.** Write availability per wiki after failover; `graph_jobs` consumption; reads and monitoring for every workspace during start-up.

**Flow.**

1. Process B starts while A holds `writer:{ws}`: `open_writer_with` returns `None`; `main` skips that slot every second. A dies. Nobody ever claims: `graph_jobs` rows accumulate until an operator restarts a process.
2. Variant: A is fenced. Its `Layout` stays alive with `stopped = true`; every job fails "writer stopped" and is released; nothing re-opens it (its background tasks keep running, see [M3](#m3-copy-state-writes-are-not-lease-guarded)).
3. Start-up: `serve` opens layouts sequentially and starts the router and monitor only afterwards; `fence_read_set` loops without a deadline until `copies − ack + 1` copies answer. One workspace whose graph set has only a reachable minority (the step-13 "Quorum wait" case at start) blocks `Layout::open` forever, so this process routes no reads for any workspace and never takes `monitor`.

**Fix.**

1. In `main`, for each `None` or stopped slot, drop the layout and re-run `open_writer_with` on a backoff of at least `renew`, one attempt per workspace at a time; expose `Layout::is_stopped`.
2. `serve`: start `Monitor` and `Router` first, then open workspaces concurrently; a workspace without a quorum waits in the background with its lease renewed, exactly as its writes wait.
3. **Test:** live: `serve(a)` then `serve(b)` for one workspace; drop A and expire the lease; assert within 15 s that `repl_lease.holder` is B and `project` on B's layout commits. Second test: with only one graph copy reachable, `serve` returns and `search` answers within one lease while the open is still waiting.

**Trade-offs.** One claim statement per workspace per backoff while the lease is held elsewhere, the same cost the monitor already pays.

---

## H3. Engine and I/O errors are classified as body rejections

**Severity:** High. **Role:** Security. **When:** Live (the misclassification, E1); Latent for the hole consequence (overlapping writes on one set plus a socket reset). **Status:** Open. [Back to summary](#issues)

**Where:** [Occupied lsn](./recover.md#3-occupied-lsn) ("A copy refused the body when its transaction failed with anything other than a guard reply, a transport error, or a resource error") and [Hole](./recover.md#4-hole) ("the hole is used only when every copy **rejected** the body"). Code: `SendError::from_query`, `transient_message`, `resource_message` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Writer::write` (`every_copy_rejected`, `queue_hole`), `Mover::on_body_error`, `repair` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** Every set; single-copy and `ack` 1 sets most.

**Flow.**

1. A guarded `apply` is in flight and the node closes the socket (restart, the 64 MiB cap of [H5](#h5-catch-up-slices-are-bounded-by-count-and-exceed-the-websocket-message-cap), a memory kill). The SDK fails every pending request with `Db(Io(ConnectionReset))`.
2. `from_query` matches only the two substring lists; `I/O error`, `memory threshold`, `read-and-deletion-only` and `datastore transaction` are not in them, so the error is `SendError::Body` → `Reply::Refused` (E1: five of six engine texts → `Body`).
3. Nobody committed and a successor is already issued → `every_copy_rejected` is true → `queue_hole`. A copy that did commit the real body answers `already` to the hole and keeps a different body at the same `(lsn, fence)`: the silent divergence recover.md's "Limit" paragraph exists to prevent.
4. Another copy committed → `on_body_error` resend → `already` (one extra send); a second reset → `mark_refused` → the repair ladder → a snapshot or refill for a transport blip.
5. A node under memory pressure (`QueryBeyondMemoryThreshold`) or a full disk (`DbReadAndDeleteOnly`): `refused` → version same, schema same → rebuilt → refuses again → `failed` / `refused_again` permanently, where the design says a resource error leaves the copy `lagging` and retried with backoff.

**Fix.**

1. Classify by variant before text: `surrealdb::err::Error::{Io, Ds, Tx, TxFailure, QueryBeyondMemoryThreshold, DbReadAndDeleteOnly, TxRetryable, QueryTimedout, QueryCancelled}` → `Resource`; only `Thrown` and field-check errors → `Body`. Extend the text fallback with the 2.7 strings (`i/o error`, `memory threshold`, `read-and-deletion-only`, `datastore`).
2. `queue_hole` only on an explicit body rejection (`Body` whose text is a `Thrown`/field-check class), never on a transport-shaped `Db` error; everything else takes `rederive_head`.
3. **Test:** unit test in `link.rs`: `SendError::from(surrealdb::Error::Db(surrealdb::err::Error::Io(ConnectionReset)))` is `Resource`, as are the three engine texts (E1 kept as the regression). Live (`fault`): `ack` 1, two copies, `RejectBodyAlways` on B, stop A's container while entry N is in flight and issue N+1; assert no `_repl_log` row tagged `hole` at N and A ends `lagging`.

**Trade-offs.** A permanently failing engine error now backs off instead of being marked `failed`; an alert on "resource error for more than N minutes" covers that.

---

## H4. Whole-log reads on the claim and rebuild paths

**Severity:** High. **Role:** Cross-role. **When:** Latent (a graph log past roughly 64 MiB, or past ~10⁵ entries for the timeout path; the graph log is never trimmed in `serve` before step 14). **Status:** Open. [Back to summary](#issues)

**Where:** [Divergence](../scale.md#divergence) and [Detect](./divergence.md#2-detect) ("rows retention already deleted do not matter", found "walking down from that tip"). Code: `report_lost` (`SELECT * FROM _repl_log;`), `Writer::fences_through` (`log_fences(…, 1, tip)`) with callers `tail_of`, `prefix_of`, `common_against` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `link::log_fences` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Every claim of a non-shard set (`Layout::open`, every takeover), every divergent commit-set rebuild, `lost` and `GraphOwner::requeue`.

**Flow.**

1. A graph copy is `failed` as divergent; `rebuild` → `LaneCopy::snapshot` → `report_lost` reads the copy's entire log, bodies included, into memory, then keeps only `entry.tag` for `lsn > common`.
2. Past the SDK's 64 MiB message cap the read resets the connection (then [H3](#h3-engine-and-io-errors-are-classified-as-body-rejections) names it a refusal); below it the reply is rendered, cloned and parsed (4–5× the log in memory). The snapshot fails before the export; the copy stays `failed`; a write short of `ack` waits in `settle_short` forever; `lost` is never called.
3. At a claim, `elect_reference` → `tail_of` reads both copies' logs from lsn 1 (six whole-log reads for three copies) while `common_point` needs only `lag + 1` rows; when the read fails, `Tail::Unreadable` is treated as `Tail::Agree`, so a longer divergent tip passes as "only behind" until its next write answers `divergent`.

**Fix.**

1. `report_lost`: `SELECT tag FROM _repl_log:{common + 1}..=` in `REPL_CATCHUP_BATCH` pages; fail the snapshot if a page cannot be read.
2. `tail_of` / `prefix_of` / `common_against`: page downward from the tip (`_repl_log:{tip − 500}..={tip}`) and stop at the first shared fence; treat only a confirmed read as `Agree`.
3. **Test:** live on `graph`: 2 000 entries of 10 KB on a scratch commit set, one entry on B only under the old fence, take over on A with the snapshot held at `Export`; assert `lost` is called once with exactly that tag and the rebuild finishes under 2 s. Second: 20 000 small entries, B misses the last; time `cluster.claim` under 300 ms.

**Trade-offs.** More round trips when two logs share nothing (rare); bounded by `REPL_LOG_RETAIN`.

---

## H5. Catch-up slices are bounded by count and exceed the WebSocket message cap

**Severity:** High. **Role:** Security. **When:** Latent (a slice over 64 MiB: 500 entries averaging more than ~128 KiB, or any large backlog of big docs). **Status:** Open. [Back to summary](#issues)

**Where:** [Catch-up](../scale.md#catch-up): "at most `REPL_CATCHUP_BATCH` (500) entries per range read". Code: `LaneCopy::catch_up` (`SELECT * FROM _repl_log:{from}..={end}` with `end = from + 500`), `link::dial` (`SdConfig::new()` with the SDK's default `max_message_size` of 64 MiB) in [writer.rs](../../../../crates/surrealastic/src/writer.rs) / [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Any copy that falls more than a slice behind on a set with large entries; the source node's shared connection.

**Flow.**

1. Copy B is 20 entries of 3.9 MiB behind; catch-up reads `1..=20` (E4).
2. The reply (~78 MB) exceeds the cap; tungstenite reports a capacity error, the SDK resets the connection and fails every in-flight request on it; the job returns `catch-up source read` and `finish` leaves B `lagging` with backoff. The same slice is retried forever: B stayed at `(0, 0, 1)` for the whole window with `catch_up_reads = [(1, 20)]`, while 17 entries (under the cap) caught up in 21 s.
3. Each retry also drops the source node's shared socket, failing live sends to every copy on that node.

**Fix.**

1. Bound a slice by bytes: read ids first (`SELECT id FROM _repl_log:{from}..={to}`), then bodies in windows under a byte budget (for example `8 × REPL_ENTRY_BYTES`), applying each window before reading the next.
2. Set `WebsocketConfig::max_message_size` explicitly in `dial` and record the value in scale.md's defaults as a design constant.
3. **Test:** E4 as a regression: 20 entries of 3.9 MiB, B lagging, `catch_up` → B reaches `in_sync` within 30 s.

**Trade-offs.** More round trips per catch-up; nothing against never catching up.

---

## H6. Commit chunking past 256 items costs about 16 ms per item

**Severity:** High. **Role:** Performance. **When:** Latent (any job over `REPL_ENTRY_DOCS` 256 items or over 4 MiB — every real bulk job once the extraction board lands; the 300-doc fixture is the largest tested). **Status:** Open. [Back to summary](#issues)

**Where:** [Write path](../scale.md#write-path) ("A shard that has items gets one entry per pack, at most `REPL_ENTRY_DOCS` … or `REPL_ENTRY_BYTES`"). Code: `commit_chunks`, `chunk_fits`, `finish_chunk`, `push_item`, `push_manifest` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::split_bytes`, `extract_statement`, `byte_len` in [body.rs](../../../../crates/surrealastic/src/body.rs).

**Affects.** `Layout::write` latency for `project` (CPU on one runtime worker before the first entry is sent); job throughput per workspace.

**Flow.**

1. A job that fits one entry takes the fast path: 250 items in 0.04 s (E5).
2. Past 256 items every item re-serialises the whole running batch: `trial = batch.clone()`, `chunk_fits` → `finish_chunk(prefix.clone(), …)` re-runs `push_item` (an `accept_sql` scan and a `logged()` deep clone per item) for up to 256 items, then `push_manifest` calls `logged()` again for each, and `byte_len` serialises every accumulated parameter.
3. Measured with ~1.5 KB Venus-shaped bodies: 500 items 7.9 s, 1 000 items 16.2 s, 2 000 items 31.8 s (E5) — about 16 ms per item, growing with body size. A 10 000-doc first import spends minutes of CPU on the writer before the first entry is sent; with the 60 KB bodies the senior pass assumed, far more.

**Fix.**

1. Keep a running byte size per carry (`item_bytes(item)` once per item, cached in `pack_items` too) and build `finish_chunk` once per emitted chunk; never clone the batch to test a fit.
2. `split_bytes`: compute each statement's `byte_len` once and find its parameters with a single `$name` token scan instead of `contains_param` per key.
3. **Test:** pure test in `layout.rs` (E5 kept): `commit_chunks` on 4 000 Venus-shaped items returns in under 2 s with every chunk `byte_len() ≤ 4 MiB`, and `t(4000) < 3 × t(2000)`.

**Trade-offs.** None on correctness; the 4 MiB bound stays approximate because `byte_len` ignores RPC framing.

---

## H7. Retention never lands past the 400 ms maintenance bound

**Severity:** High. **Role:** Cross-role. **When:** Live once a trim range covers more than a few thousand `_repl_log` rows (the first retention run after a restart, which deletes everything every copy has applied; the first run after a copy catches up from an outage; or simply a set past ~5 000 entries between runs). **Status:** Open. [Back to summary](#issues)

**Where:** [Log retention](../scale.md#log-retention) and [Retention](./recover.md#9-retention). Code: `Mover::retain` (`DELETE _repl_log:..=` and `DELETE _layout_commit:..=`), `aged_through`, `Mover::verify_rows`, and `layout::ensure_one` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) / [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Cluster::maint_raw` / `maint_json` wrap every statement in `timeout(PROBE_DIAL /* 400 ms */)` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs).

**Affects.** Every trimmed set (all shard sets), search-node disk on a 1 GB cap, the 30 s row check, schema changes on a busy copy.

**Flow.**

1. 12 000 entries on a scratch set; `retain` computes `DELETE _repl_log:..=11999`. The repo's own measurement is ~80 µs per row (7.9 s per 100 000, recover.md step 6).
2. `maint_raw` gives up at 400 ms and drops the socket; `deleted_ok.is_err()` leaves `set.trimmed` unchanged; `retain` still returns `Ok(())` (E6: two calls, 1.0 s each, `trims +0`, all 11 998 rows still present). SurrealDB cancels the statement when the client goes away, so the same delete is re-issued by every trigger and never lands. `REPL_LOG_RETAIN` and `REPL_LOG_RETAIN_SECS` cannot be enforced; the node fills → `no space left` → red.
3. `aged_through` runs `SELECT VALUE id FROM _repl_log WHERE at < … ORDER BY id DESC` — a field scan of `_repl_log`, against the "no field scan" rule — under the same bound; on timeout it returns 0, so the age limit is silently dead on exactly the sets that need it. `verify_rows` (2 + 2 × tables statements, 19 tables on a graph set) never completes on a large copy, and `ensure_one` silently skips a copy whose DDL exceeds 400 ms, which then refuses the first body that needs it.

**Fix.**

1. Give retention, the row check and schema DDL their own budget on the maintenance connection (for example `IO_TIMEOUT`, 120 s) and delete in bounded ranges (`..=trimmed + 5 000`), recording `trimmed` after each range.
2. Compute the age cut by walking down from the head in key-range pages (`_repl_log:{head − 500}..={head}` selecting `id, at`), or skip it when the head row's `at` is younger than the limit.
3. Count a maintenance timeout as an error (log it once per set), and compare `count()` per table separately so one slow table does not void the row check.
4. **Test:** E6 as a regression: 12 000 entries, one `retain`, `log_ids(1..=11998)` empty and `trims()` increased; `EXPLAIN` on the age query shows a key-range iterator.

**Trade-offs.** A long delete holds RocksDB work on the node for longer; bounded ranges spread it.

---

## M1. The commit queue is never trimmed on a graph commit set

**Severity:** Medium. **Role:** Architect. **When:** Latent (weeks of `serve`). **Status:** Open. [Back to summary](#issues)

**Where:** [Log retention](../scale.md#log-retention): "`_layout_commit` is the shards' queue, so it has its own floor … bounded by the same limits". Code: `Mover::retain` returns at `set.commit && pool == "graph" && !trim_graph` before the `_layout_commit` delete; `alert_log_size` counts `_repl_log` only.

**Affects.** Graph volumes: every item body is stored three times per commit and the queue copy is never removed.

**Flow.** Each job commits → `retain_scheduled` → early return → `_layout_commit` grows by the full item list of every commit forever; the lowest-cursor floor and the retain limits never apply on the graph set.

**Fix.** Split the early return so `commit_through` and the `DELETE _layout_commit:..=` still run for graph sets while `_repl_log` waits for the archive; count `_layout_commit` in the alert. **Test:** live with `trim_graph = false`: 20 commits on a scratch commit set, `layout.retain()`, `_layout_commit:1..=19` gone on every graph copy and `_repl_log` untouched.

**Trade-offs.** None for a point-in-time restore, which replays `_repl_log`; a refill reads `_layout_item` when a shard is behind the oldest `_layout_commit` row.

**Decision:** [D2. Trim the commit queue on graph sets before step 14](#d2-trim-the-commit-queue-on-graph-sets-before-step-14).

---

## M2. A multi-chunk job that fails on a later chunk strands its earlier chunks

**Severity:** Medium. **Role:** Cross-role. **When:** Latent (a job over 256 items or 4 MiB whose later chunk fails, above all a repeating error such as `key collision`). **Status:** Open. [Back to summary](#issues)

**Where:** [Write path](../scale.md#write-path) step 1: "Not acked (or `key collision`): the call fails, and nothing is sent to a shard". Code: `Layout::write` (`fan_out` only after every chunk), `commit_chunks` (each chunk is its own `_layout_commit` entry), `jobs::run_job` (`mark_failed` on `repeats`).

**Affects.** The projection invariant "search is behind the graph or equal to it".

**Flow.**

1. Chunks 1..k−1 commit on the graph with their `_layout_item` and `_layout_commit` rows; chunk k fails; `write` returns before `fan_out`.
2. The in-memory queue never learns of them. The job is released; if it is re-run, the same bodies re-commit (idempotent). If the failure repeats, the row is marked `failed` and the docs of chunks 1..k−1 are on the graph and on no shard.
3. Any later successful write sets each shard cursor to its own lsn, so `lag()` reads 0 while those docs are absent from `@@` until a writer restart replays `_layout_commit`.

**Fix.** Fan out every committed chunk under its own lsn before returning the error (or apply per chunk as it commits, which the commit set already does per entry). **Test:** live (`layout_live` harness): a 300-item write whose 260th item collides on `key`; assert the shard copies hold chunk 1's items and the cursor is at chunk 1's lsn.

**Trade-offs.** Shard entries per chunk instead of one per job; a re-run re-projects the same docs, as the design already assumes.

---

## M3. Copy-state writes are not lease-guarded

**Severity:** Medium. **Role:** Cross-role. **When:** Live in the window between a lease moving and the old writer's next renew tick (a GC pause, a partition to Postgres but not to SurrealDB). **Status:** Open. [Back to summary](#issues)

**Where:** [Failure detection](../scale.md#failure-detection): "Copy state is written by that wiki's writer"; Roles: a writer never writes without the lease. Code: `store::set_copy_state`, `store::fail_copy` (plain `UPDATE`s) in [store.rs](../../../../crates/surrealastic/src/store.rs), unlike `set_copy_position`, `set_node_state` and `switch_copy_databases`; writers `mark_lagging`, `promote_at_head`, `finish`, `fail_at` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); the layout's probe and placement tasks in [layout.rs](../../../../crates/surrealastic/src/layout.rs) never consult `Writer::is_stopped`.

**Affects.** `repl_copy.state` as the router reads it; placement rows.

**Flow.**

1. The new writer claims and promotes copies to `in_sync` in Postgres.
2. The old writer's outstanding entry answers `fenced` (`stopped = true`) while another late reply is a `gap` → `mark_lagging` writes `lagging`; its probe keeps calling `force_lagging` on copies it still believes lag (E14: after the lease moved, the old writer's `force_lagging` set the row to `lagging`).
3. The new writer's memory says `in_sync`, so it never rewrites the row; the router excludes the copy until a writer restart.

**Fix.** Add the `repl_lease` predicate (`holder`, `fence`, `lease_until > now()`) to `set_copy_state`, `fail_copy` and `set_copy_position`, threading `(lease, holder, fence)` from the writer; make the layout's pump, probe, sweep, placement and watch tasks exit when `writer.is_stopped()` (and [H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor) drops the layout). **Test:** E14 as a regression: after the lease moves, `force_lagging` from the old writer leaves `repl_copy.state` at `in_sync`.

**Trade-offs.** One join per state change; a stale writer's in-memory state no longer reaches Postgres, which is the intent.

---

## M4. A graph_jobs row is stranded when its claimant dies

**Severity:** Medium. **Role:** Architect. **When:** Live (`serve` or a job runner killed or panicked between `claim_job` and `record_sha` / `release_pending` / `mark_failed`). **Status:** Open. [Back to summary](#issues)

**Where:** [step 7](./plan.md#7-step-enqueue) ("One writer claims the row") and [step 6, Graph not acked](./plan.md#6-step-project) (only a clean failure releases the claim). Code: `claim_job` (`state = 'pending' AND (g.owner IS NULL OR g.owner = $2)`) in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs); the sidecar's `enqueue_graph_job` keeps `owner` for a pending row in [queue.rs](../../../../crates/venus-sidecar/src/queue.rs); `holder_name` gives every process start a new name.

**Affects.** The wiki's `graph_jobs` row: projection stops updating for that wiki.

**Flow.**

1. `claim_job` sets `owner = H1`. The process dies.
2. The restarted process is H2: `claim_job` returns `None` every second and nothing is logged (E7: after the lease moved, `None`; after a flush, `None`; row `pending`, owner `holder-a`).
3. The sidecar's next flush coalesces into the pending row and keeps `owner`. Only `lost` → `requeue` or manual SQL clears it. [L4](#l4-a-bad-heading-block-id-panics-and-a-repeating-job-error-is-not-known)'s panic reaches this on every restart with a fixed `VENUS_GRAPH_HOLDER`.

**Fix.** Reclaim a stale claim in the same CTE: `(g.owner IS NULL OR g.owner = $2 OR NOT EXISTS (SELECT 1 FROM repl_lease l WHERE l.holder = g.owner AND l.lease_until > now()))`, or age on `claimed_at`. **Test:** E7 as a regression (Postgres-only): claim as A, move the lease to B, `claim_job(…, B)` returns `Some`.

**Trade-offs.** None; the lease row is already the authority in the claim.

---

## M5. Guard replies are recognised by substring in any statement error

**Severity:** Medium. **Role:** Security. **When:** Latent (a statement error whose text contains `fenced`, `gap at`, or `divergent`: an owner `THROW` or `ASSERT` message, or an engine message that echoes a value or record id). **Status:** Open. [Back to summary](#issues)

**Where:** [Guarded write](../scale.md#guarded-write) ("Replies `ok`, `already`, `fenced`, `gap at N`, `divergent`"). Code: `guard::classify` applied to every statement error in `link::parse_reply` / `link::apply`; `Writer::write` (`Reply::Fenced` → `stopped`) in [guard.rs](../../../../crates/surrealastic/src/guard.rs) / [link.rs](../../../../crates/surrealastic/src/link.rs) / [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** The whole writer (every set in the process), catch-up starts, copy rebuilds.

**Flow.**

1. A Venus body fails a field type check on a value that contains the word `fenced`; SurrealDB's error echoes the value; `classify` reads it as the guard's `fenced` (E3a: `ApplyReply { status: Fenced }`).
2. `Writer::write` sets `stopped`; the entry rolls back at the tip with `Err("fenced")`; every later write on every set fails "writer stopped" (E3b, E3c); the renew loop exits within 3 s and the lease lapses — and the process never re-opens its layouts ([H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)). The body-result variant of this concern was **disproved**: with the guard script's shape SurrealDB returns only `NONE` and the transaction's `RETURN` objects, so a stored `status: ok` never reaches `parse_reply` (E2).

**Fix.** Throw unguessable markers from the guard (`__repl_fenced__`, `__repl_gap__ {n}`, `__repl_divergent__`) and match the whole message; classify only errors raised before the first body statement; anything else is `Body`. **Test:** E3a as a regression: a type error on the value `fenced` returns `Err`, and `writer.write(Body::statement("THROW \"fenced\""))` leaves the writer running and the copy `refused`.

**Trade-offs.** None.

---

## M6. A catch-up refusal never enters the refused repair ladder

**Severity:** Medium. **Role:** Architect. **When:** Latent (a copy that missed the live write and deterministically rejects the replayed entry: schema drift while down, an engine difference mid rolling upgrade). **Status:** Open. [Back to summary](#issues)

**Where:** [Refused body](../scale.md#refused-body): "A copy is `refused` when its transaction failed on a body that another copy committed from the same `prev`" — a replayed entry is such a body. Code: `LaneCopy::catch_up` (`job.rejected += 1; bail!("catch-up refused at lsn …")`) and `Mover::finish` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** The copy, and a claim that needs it for `ack`.

**Flow.**

1. Copy C is down when entry N lands; it returns and the probe starts catch-up.
2. The replay of N fails with a body error → "catch-up refused" → `lagging` with backoff (≤ 60 s) → the same replay forever; C never becomes `refused`, so version, `ensure`, the one resend and the rebuild never run.
3. If C is needed for `ack`, every later claim fails at `load_set` with the same error: the workspace is unclaimable until C is repaired by hand.

**Fix.** On the second refusal of the same lsn on replay, run `on_body_error`'s ladder (version → `ensure` + one resend → rebuild or refill). **Test:** live (`fault`): pause B, write N, redefine a field on B with a breaking `ASSERT`, resume B; assert B ends `refused` then repaired, not perpetually `lagging` with `rejected_replays()` climbing.

**Trade-offs.** A copy that rejects one replay for a transient reason is still not refused (the second rejection is required).

---

## M7. Malformed persisted rows are handled asymmetrically

**Severity:** Medium. **Role:** Security. **When:** Latent (a malformed `_layout_item.body`, `_layout_commit.items[]` entry, or `_repl_log.body`: hand edit, corrupt restore, an older writer, a JSON `null` parameter). **Status:** Open. [Back to summary](#issues)

**Where:** [Item table](../scale.md#item-table) and [The log](../scale.md#the-log). Code: `ItemPages::next` (`Body::from_logged(…)?`), `items_from` (`filter_map(… .ok())`), `entries_from_log` (`Body::from_logged(…).ok().unwrap_or_default()`) in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** Every refill, replay, and queue rebuild.

**Flow.**

1. One malformed `_layout_item` row: pages are read unfiltered before `Fill::holds(key)`, so the hard error fails every refill of every shard — a shard with no copy left cannot be rebuilt.
2. A malformed `_layout_commit.items[]` entry is silently skipped by refills, replays and queue rebuilds: the doc never reaches search and the cursor moves on.
3. A log row whose body does not parse is replayed as an **empty** body: the target stores an empty log row at that lsn and advances, and later catch-ups from that copy propagate it.

**Fix.** One policy: refuse loudly (a `failed` copy with a reason and one log line per bad row) everywhere; never substitute an empty body; `report_lost` reads a tag range and fails the snapshot if it cannot. **Test:** live: corrupt one `_layout_item.body` on the commit set, wipe a shard; assert the refill names the key and marks the set, and that a bad `_repl_log.body` is never replayed as empty.

**Trade-offs.** A set with one corrupt row stops instead of limping; the operator gets the row id.

---

## M8. Degenerate map rows ack nothing or panic

**Severity:** Medium. **Role:** Security. **When:** Latent (operator SQL, a restored backup, or `upsert_set` misuse). **Status:** Open. [Back to summary](#issues)

**Where:** [Postgres tables](../scale.md#postgres-tables) (`copies`, `ack`, `shard_count` have no stated bounds). Code: DDL in [store.rs](../../../../crates/surrealastic/src/store.rs) (no CHECK constraints), `Writer::write` (`ack as usize`), `read_set_need`, `shard_for` (`rem_euclid`), `place_set`.

**Affects.** Ack correctness, set liveness, placement.

**Flow.**

1. `ack = 0`: `committed.len() >= 0` after the first reply → `write` returns `Ok(1)` with no copy committed, `_repl:state` at 0, no log row, the only copy `refused` (E8a); the job is marked done; the next write gaps on every copy.
2. `ack < 0`: `ack as usize` wraps; every lsn stays `occupied`. `ack > copies`: the claim waits for a quorum that cannot answer ([H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)).
3. `shard_count = 0` or `shard_count_next = Some(0)`: `shard_for` panics "remainder with a divisor of zero" (E8b) in `fan_out` after the commit landed, and in every keyed router read where the `JoinSet` swallows the panic as an empty result.
4. `copies = 0`: `place_set` removes every copy but the last and drops their databases.

**Fix.** `CHECK (copies >= 1 AND ack >= 1 AND ack <= copies)`, `CHECK (shard_count >= 1 AND (shard_count_next IS NULL OR shard_count_next >= 1))`, `CHECK (weight >= 0)` in the DDL; clamp in `write` (`ack.clamp(1, copies)`); validate in `upsert_layout` / `set_graph_copies`; make `shard_for` return an error. **Test:** E8 as a regression: `ack = 0` is refused at `upsert_set`; `shard_for(1, 0)` is `Err`.

**Trade-offs.** A restored backup with bad rows fails the migration loudly instead of misbehaving quietly.

---

## M9. One gate per node connection and no dial or request timeout

**Severity:** Medium. **Role:** Performance. **When:** Live (serialisation); Latent (a paused peer after the connection was dropped). **Status:** Open. [Back to summary](#issues)

**Where:** [Protocol](../scale.md#protocol): "One connection per node per process … requests multiplexed"; [Failure detection](../scale.md#failure-detection): timeouts everywhere else. Code: `Conn { gate: Mutex<()> }` taken by every function in [link.rs](../../../../crates/surrealastic/src/link.rs), including the router's `spawn_query`; unbounded callers of `Cluster::conn` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) (`rederive_head`, `common_against` inside `write`'s reply loop, `LaneCopy::catch_up`, `fences_through`) and [layout.rs](../../../../crates/surrealastic/src/layout.rs) (`build_copy` → `run_body`, `remove_database`).

**Affects.** Shard write parallelism, read latency (hydrate budget 100 ms), claim reads, the write loop, the probe task, placement.

**Flow.**

1. The SDK multiplexes RPCs by id and every script carries `USE NS … DB …`; the gate buys nothing and serialises: both shards' entries to one search node apply one after another; router reads and hydrate queue behind writes and catch-up slice reads (E12: eight concurrent `SLEEP 500ms` took 4.04 s).
2. Claim reads (`read_one`, `state_row`) are wrapped in 400 ms **including the gate wait**: a copy busy with another set's entry reads as `Miss`; two misses make an `ack 1` claim drop it.
3. The WebSocket engine has no connect or request timeout and `query_timeout` does not apply to it (E11: a dial to a black-holed address did not return within 3 s). A `divergent` reply whose `common_against` then hits a paused copy never returns, so the job runner is stuck; a refill pausing mid-`run_body` hangs the probe task holding the shard's apply lock; a paused replaced home stops placement for every set.

**Fix.** Remove the gate (keep the `fault` flags, which are already atomics); add a `Cluster::live_query` helper that wraps `conn()` plus the statement in a per-call-class timeout (probe 400 ms, maintenance 30 s, repair 120 s) and wrap `dial` in a 2 s connect timeout; `rederive_head` and `common_against` must never run unbounded on the write path. **Test:** E11 and E12 as regressions: `conn` to a black hole fails within ~2 s; eight concurrent `SLEEP 500ms` finish under 1.5 s.

**Trade-offs.** In-flight concurrency to a node rises from 1 to the number of lanes plus the router; the guard still serialises per copy through `_repl:state`.

---

## M10. The write path drains and materialises the shard backlog

**Severity:** Medium. **Role:** Performance. **When:** Live after any shard outage (the drain); Latent (a trimmed commit set; an outage long enough to accumulate a backlog). **Status:** Open. [Back to summary](#issues)

**Where:** [Write path](../scale.md#write-path) step 4 and plan step 5 ("the write path reads only memory: no dial, no reconnect, no Postgres read"; "the write drains that shard's queue first"). Code: `Inner::apply_in_order` → `drain_queue` → `trimmed_behind` (Postgres reads, `node_ready` TCP probes, `maint_json`) → `refill_trimmed` (an inline refill, no backoff); `Pending { items }`, `rebuild_queue`, `replay_tail` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** Job latency; `venus-graph` memory; restart time.

**Flow.**

1. Both copies of a shard are down while 300 jobs queue 300 `Pending`s, each holding every item body. The nodes return; the next `Layout::write` commits, then `apply_in_order` drains all 300 serially before its own commit (3–6 s; 10 000 queued commits → minutes) while the pump can only `try_lock`.
2. If the commit set was ever trimmed (`commit_trimmed > 0`, every scratch test and step 14's `serve`), every `drain_queue` — even with an empty queue — first runs `trimmed_behind`: two Postgres reads, a blocking TCP probe per copy and a maintenance read, and a full inline refill when the cursor is behind.
3. `refill_trimmed` from the probe tick has no backoff: a build that keeps failing restarts every second, re-reading the item table and rewriting the shard each time.
4. On a takeover, `rebuild_queue` reads the whole `_layout_commit` backlog into memory per shard and `replay_tail` reads it again, replaying serially inside `Layout::open`.

**Fix.** Drain at most N commits or T ms, then queue the new commit and let the pump continue (order is kept); move `trimmed_behind` to the probe and have `drain_queue` trust a flag; `back_off` for `refill_trimmed`; keep `(commit, fence)` in `Pending` and read bodies from `_layout_commit` at apply time; page the queue rebuild. **Test:** live: stop both search nodes, write 300 commits touching one shard, start them, time one more 1-doc `write` (under 1 s); a trimmed commit set with a shard whose `run_body` fails every time → `cluster.refills()` stays at 1 over 5 s.

**Trade-offs.** A later commit may land a pump tick later instead of inside the call, which the design already allows as queued apply.

---

## M11. The snapshot transport trusts its temp file and a truncated import

**Severity:** Medium. **Role:** Security. **When:** Latent (a shared host for the temp file; a truncated transfer under TLS). **Status:** Open. [Back to summary](#issues)

**Where:** [Snapshot](../scale.md#snapshot) steps 2–5. Code: `dump_path`, `recv_dump`, `import`, `exchange`, `import_failed`, `IO_TIMEOUT` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Affects.** Every snapshot and refill build.

**Flow.**

1. The dump is written to `/tmp/surrealastic-{pid}-{n}.surql` by `File::create` (symlinks followed, umask permissions) and re-opened for import after an arbitrary gap (`Empty` stop, `report_lost`): another local user reads the whole export, or swaps the file so attacker SurrealQL is imported as root into the copy.
2. `exchange` tolerates `UnexpectedEof`, and `import_failed` accepts any body that is neither a JSON array nor contains `"status":"ERR"` (E10: two truncated bodies → `false`). A truncated import under TLS passes as success; `_repl:state` is set to `L0` and the copy is switched in with missing rows until the 30 s row check rebuilds it.
3. `TcpStream::connect` has no connect timeout and `IO_TIMEOUT` is per read, so a black-holed source holds the build slot and the copy lock indefinitely.

**Fix.** Create the dump with `O_EXCL` and mode 0600 in a private directory and import from the open handle; check `Content-Length` when present and treat a short body as failure; a connect timeout and an overall deadline. **Test:** E10 as a regression (`import_failed` on a truncated array is `true`); a unit test with a local TLS listener that closes mid-body fails the import.

**Trade-offs.** None.

---

## L1. Router error classification ejects nodes on link words

**Severity:** Low. **Role:** Security. **When:** Latent (a statement error whose text contains a link word). **Status:** Open. [Back to summary](#issues)

**Where:** [Read path](../scale.md#read-path) step 4: "A statement the database rejects is returned as that error, and the node stays eligible." Code: `router::fail_kind` / `is_link` on the error text, which includes the whole query (`query_json_last` adds `query {sql}`) in [router.rs](../../../../crates/surrealastic/src/router.rs) / [link.rs](../../../../crates/surrealastic/src/link.rs).

**Flow.** `THROW "connection closed"` → `Err("timeout")` and the node is ejected for 5 s; the next read of the set returns `behind` (E9). A `behind` whose query text contains a link word is reported as `timeout`.

**Fix.** Classify on the `SendError` variant as `link.rs` does; never include the query text in the chain that `fail_kind` sees. **Test:** E9 as a regression: the statement error is returned verbatim and the node stays eligible.

---

## L2. The dev shape is seeded into every deployment

**Severity:** Low. **Role:** Architect. **When:** Latent (production node ids or hosts differ from `0,1,2,4,5` at loopback). **Status:** Open. [Back to summary](#issues)

**Where:** [Shape](./plan.md#shape) ("In dev, `node_id` is the port minus 28730"); [Replacement and join](../scale.md#replacement-and-join) (ids from `repl_node_seq`). Code: `migrate_allocation` → `seed_nodes` on every `serve`, `ensure_wiki_pool` → `members()` from the `NODES` constant rather than `repl_node`, the fixture wiki seeded whenever nothing was carried, `LIKE` with unescaped `%`/`_` in `wiki_layout`/`copy_pairs`, and a non-UUID workspace that makes `claim_job`'s `$3::uuid` error every second — all in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs).

**Flow.** Every `serve` start inserts loopback nodes `0,1,2` (and `4,5` under `GRAPH_COPIES > 1`, colliding with real ids) as `up`; a new wiki's copies are homed on them until placement moves them; the monitor probes phantoms and marks them `down`; `pool_health` is red meanwhile.

**Fix.** Seed only under an explicit dev flag or when `repl_node` is empty; read members from `repl_node`; seed the fixture wiki only in tests; `left(set_id, length($1)) = $1` for the prefix matches; validate workspace ids as UUIDs at start-up. **Test:** Postgres-only: `migrate_allocation` twice with a pre-existing `repl_node` set `{"3"}` inserts no `0` row.

---

## L3. Identifiers and HTTP headers take map rows unescaped

**Severity:** Low. **Role:** Security. **When:** Latent (a map name containing `⟩` or CR/LF; operator-controlled input). **Status:** Open. [Back to summary](#issues)

**Where:** [Postgres tables](../scale.md#postgres-tables) (`namespace`, `database`). Code: `guard::quote_ident` (wraps in `⟨ ⟩` with no escape for `⟩`), `link::ensure` / `raw` / `query_json` / `script`, and `http::Request::new` (`surreal-ns: {namespace}\r\nsurreal-db: {database}` with the root Basic auth) in [guard.rs](../../../../crates/surrealastic/src/guard.rs) / [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.** A namespace of `search⟩; USE DB x; REMOVE TABLE victim; USE NS ⟨search` runs the `REMOVE TABLE` on the node and returns normally (E15); a name with CRLF injects a header or a body into the export/import request.

**Fix.** `quote_ident` refuses `⟨ ⟩ \r \n \0` and control characters (fail closed); `Request::new` validates header values. **Test:** E15 as a regression: the name is refused and `victim` survives.

---

## L4. A bad heading block id panics and a repeating job error is not known

**Severity:** Low. **Role:** Cross-role. **When:** Latent (a `HeadingBlock.block_id` with `-`, `.` or a space — anything the next board's extractor derives from heading text; duplicate block ids). **Status:** Open. [Back to summary](#issues)

**Where:** [step 6](./plan.md#6-step-project) ("A failure that would repeat (`key collision`, an invalid doc id) marks the row `failed`"). Code: `heading_blocks` → `quoted_bare` (`assert!`, while `doc_id` gets the graceful "doc id must be" error) and `jobs::repeats` (knows two messages) in [project.rs](../../../../crates/venus-graph/src/project.rs) / [jobs.rs](../../../../crates/venus-graph/src/jobs.rs).

**Flow.** Three `run_job` calls with duplicate block ids each return `Err("heading block id h2 repeats")` and re-queue: `attempts` 1, 2, 3, the row still `pending` — in `serve` that is one Postgres write and a full `project` build per second forever (E13). A block id `h-2` panics at `quoted_bare` after the claim; the row is left `pending` with `owner` set ([M4](#m4-a-graph_jobs-row-is-stranded-when-its-claimant-dies)) (E13).

**Fix.** Validate `block_id` like `doc_id` with an error, and add both messages to `repeats`; cap `attempts`. **Test:** E13 as a regression: both docs end as a `failed` row with `owner` released.

---

## L5. Configuration knobs accept zero and cast silently

**Severity:** Low. **Role:** Security. **When:** Latent (misconfiguration). **Status:** Open. [Back to summary](#issues)

**Where:** [Defaults](../scale.md#defaults). Code: `env_u64` and the `as u32` casts in [config.rs](../../../../crates/surrealastic/src/config.rs); `Writer::write`'s lease check compares the local clock with Postgres `lease_until`.

**Flow.** `REPL_RENEW_MS=0` → a renew per tick in a hot loop; `REPL_PROBE_MS=0` → probe and placement hot loops; `REPL_LEASE_MS=0` → always "lease expired"; `REPL_LOG_RETAIN=0` → the tip row is deleted each run; `REPL_ENTRY_DOCS=4294967296` → `as u32` = 0; a host clock more than one lease ahead of Postgres refuses every write while Postgres still shows the lease held.

**Fix.** Per-knob minimums in `Config::from_env`, `try_from` instead of `as`, log the effective values once, and compare against Postgres's clock (`now()` returned by `claim_lease`). **Test:** unit test on `Config` with every knob at 0 and at `u64::MAX`.

---

## L6. Small concurrency hardening

**Severity:** Low. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#issues)

- `LaneCopy::catch_up` pins a `Notified` before the source read but never calls `enable()`, so a `notify_waiters()` before the first poll is lost and the wait can run to `SOURCE_WAIT` (8 s). The write gate has the same shape without a yield, so it is safe in practice. Fix: `wait.as_mut().enable()`.
- `LaneCopy::send`'s 8 s timeout does not abort the spawned `apply`: the lane takes the next job while the old request may still complete on the old connection (the guard keeps it correct). Fix: keep the `JoinHandle` and abort it.
- `link::cached` is not single-flight: every lane, the probe and the router dial concurrently after a `disconnect`. Fix: a per-node `OnceCell`.
- `Writer::write` returns a Postgres error from `set_copy_state` for a lagging copy after the lsn was issued, so `occupied` is never set and the copy is not settled. Fix: log and continue as the resend branch does.
- `admit_unseen`'s "silent for `down`" is measured from the claim: `unseen_since` is set once in `load_set` and never reset, contrary to its comment.
- `lane.send` failing mid-fan-out leaves earlier lanes holding an entry the head then rolls back (Latent: a lane panic or `close_lanes`).

---

## L7. Control-plane polling and NOTIFY amplification

**Severity:** Low. **Role:** Performance. **When:** Live. **Status:** Open. [Back to summary](#issues)

- The `repl_*` triggers are `FOR EACH STATEMENT`, so a 0-row `set_copy_state` / `set_copy_position` still sends `NOTIFY repl_map`, and every process then reloads the whole map. Fix: `WHEN (OLD.state IS DISTINCT FROM NEW.state)` row triggers.
- `apply_nodes` kicks placement on every node snapshot; `place_all` is three Postgres reads per set, every second while any node is down.
- `monitor::tick` runs `drained_nodes`, `load_nodes` and `node_database` per node every second (eight queries per second with six nodes); cache `node_database` per snapshot.
- `main` calls `claim_job` → `ensure_graph_jobs` (`CREATE TABLE IF NOT EXISTS`) per workspace per second; run it once in `serve`.
- The pump wakes every 200 ms to inspect an empty queue; `probe`/`sweep`/`place` are fixed-cadence sleeps.

---

## L8. API surface and redundant work

**Severity:** Low. **Role:** Security. **When:** Live. **Status:** Open. [Back to summary](#issues)

- `Router::read_set` / `read_layout` run raw SQL without `accept_read`, so a router-only process can write to copies, against the Roles table; `testing_copy_urls`, `testing_node_url`, `freeze_map`, `raw`, and `apply` are public in release builds (a caller can redirect reads and the root signin to any URL). Gate under `fault`.
- `Item.rids` is never validated in the crate: `shard_body` runs `DELETE type::record($layout_rid)`, so a rid naming `_repl:state`, `_layout:cursor` or `_repl_log:*` deletes the layer's own rows on a shard and is persisted in `_layout_rids` for replay; a non-record string makes every copy refuse the shard entry and the pump retries every 200 ms. Validate in `push_item` / `shard_body`.
- `accept_sql` is a denylist: `SET n = n + 1`, `array::append(n, …)`, `SLEEP`, and `RETURN` (which would end the guarded transaction before the log row) pass; `create_without_id` false-positives on the word "create" inside a literal. Make it an allowlist of statement heads (`UPSERT`, `DELETE`, `RELATE`, `LET`, `IF`, `SELECT`).
- `apply` re-runs `accept_sql` per copy after `write` did, lower-casing the whole SQL twice and scanning it eight times, and deep-clones `logged()` per copy (~50 MB of traffic per 4 MiB entry); build the script and the logged body once per `Arc<Entry>`.
- `import` buffers the whole response three times (`Vec<u8>`, `String`, `Value`); stream it. `Layout::read` is serial per shard with a full shard timeout each (not used by `serve`).

---

## Cross-role failure chains

Each chain was verified in source; the linked issues carry the fix.

1. **Text classification → self-fencing → no recovery.** An engine error echoing the word `fenced` ([M5](#m5-guard-replies-are-recognised-by-substring-in-any-statement-error)) stops the writer for every set; the renew loop exits and the lease lapses within 10 s; the process never re-opens its layouts ([H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)), so a single-process deployment loses writes until a restart while looking healthy.
2. **Unbounded log → whole-log read → cap → misclassified error.** The graph log is untrimmed by design; `report_lost` and `fences_through` read it whole ([H4](#h4-whole-log-reads-on-the-claim-and-rebuild-paths)); past 64 MiB the SDK resets the socket and reports `Db(Io(…))`, which [H3](#h3-engine-and-io-errors-are-classified-as-body-rejections) turns into a refusal — so a divergent copy on a long-lived wiki is "refused" by its own rebuild and a behind copy is caught up without a divergence check.
3. **Shared gate → head-of-line blocking → wrong verdicts.** One mutex per node ([M9](#m9-one-gate-per-node-connection-and-no-dial-or-request-timeout)) puts every request behind slice reads, refills and big entries; the 400 ms claim read then counts a busy copy as `Miss`, the 2 s router read ejects a healthy node, and the 400 ms maintenance bound ([H7](#h7-retention-never-lands-past-the-400-ms-maintenance-bound)) cancels the very delete that would shrink the log.
4. **Crash mid-claim → stranded queue.** A panic in `project` ([L4](#l4-a-bad-heading-block-id-panics-and-a-repeating-job-error-is-not-known)) or a kill between `claim_job` and its release leaves `owner` set; neither the next holder nor the sidecar's flush can reclaim it ([M4](#m4-a-graph_jobs-row-is-stranded-when-its-claimant-dies)).
5. **Deployment delta → total outage.** A hostname or `wss://` URL makes `node_ready` false for every node; the monitor and the layout agree that everything is `down` and writes and reads stop ([H1](#h1-the-health-probe-rejects-hostnames-and-tls-urls)).
6. **Chunk cliff → stalled writer → renewal noise.** Past 256 items the commit costs ~16 ms per item of CPU before the first entry is sent ([H6](#h6-commit-chunking-past-256-items-costs-about-16-ms-per-item)); during that time the job holds the claim, `graph_jobs` is re-queued on any interruption, and the `_layout_commit` rows of a partially committed job strand on a later-chunk failure ([M2](#m2-a-multi-chunk-job-that-fails-on-a-later-chunk-strands-its-earlier-chunks)).

## Verification experiments

Edge-case tests derived from the Domain Context Profile and executed during the review to confirm or disprove hypotheses. Scratch tests were removed after running; the three source files that carried in-module tests were restored to their recorded sizes and the working-tree diff hash re-checked.

| # | Target / Issue | Edge-case test | Outcome | Observed result |
| --- | --- | --- | --- | --- |
| E1 | H3 | `SendError::from` on `Db(Io(ConnectionReset))` and five engine texts (in-module unit test) | Confirmed | `I/O`, memory threshold, read-and-deletion-only, datastore transaction, "I/O error: connection reset" → `Body`; only "no space left" → `Resource` |
| E2 | M5 | `apply` a body whose `UPSERT` result text contains `status: ok`, then the same with a later `THROW` | Disproved | Genuine `Ok(applied_lsn 1)` and `Err(boom)`; inside the guarded transaction SurrealDB returns only `NONE` and the `RETURN` objects (`num_statements() = 4`), so body results never reach `parse_reply` |
| E3 | M5 | `apply` a type error on the value `fenced`; `write(THROW "fenced")`; a second write | Confirmed | `ApplyReply { status: Fenced }`; `Err("fenced")` with `is_stopped = true`; next write `Err("writer stopped")` |
| E4 | H5 | 20 entries of 3.9 MiB, B lagging, `catch_up` (17 entries as the control) | Confirmed | `catch_up()` → `Err(catch-up source read …)`; B stayed `lagging` at `_repl:state (0,0,1)` for 25 s, `catch_up_reads = [(1, 20)]`; the 17-entry control caught up in 21 s |
| E5 | H6 | `commit_chunks` on 250, 500, 1 000, 2 000 Venus-shaped items | Confirmed | 0.04 s; 7.86 s; 16.20 s; 31.83 s — a cliff past 256, then ~16 ms per item |
| E6 | H7 | 12 000 entries on two copies, `retain` twice | Confirmed | `Ok(())` in 1.0 s each, `trims +0`, all 11 998 rows still present |
| E7 | M4 | `claim_job` as A, move the lease to B, claim as B, repeat after a coalescing upsert | Confirmed | `Some`, then `None`, then `None`; row `pending`, owner `holder-a` |
| E8 | M8 | `ack = 0` set with `RejectBodyAlways`; `shard_for(1, 0)` | Confirmed | `write` → `Ok(1)`, `_repl:state (0,0,1)`, no log row, copy `refused`; `shard_for` panics |
| E9 | L1 | `Router::read_set` with `THROW "connection closed"`, then a plain read | Confirmed | `Err("timeout")`, then `Err("behind")` — the node was ejected |
| E10 | M11 | `import_failed` on two truncated JSON bodies | Confirmed | `false` (accepted) for both; a real `ERR` → `true` |
| E11 | M9 | `Cluster::conn` to a black-holed address under a 3 s timeout | Confirmed | Did not return within 3 s |
| E12 | M9 | Eight concurrent `SLEEP 500ms` on one node through `raw` | Confirmed | 4.04 s (serialised; ~0.5 s if multiplexed) |
| E13 | L4 | `run_job` with duplicate block ids ×3; a block id `h-2` in a spawned task | Confirmed | `Err("heading block id h2 repeats")`, `attempts` 1→3, row `pending`; `h-2` panicked at `project.rs` `quoted_bare`, row left `pending` with `owner` set |
| E14 | M3 | Old writer `force_lagging` after the lease moved to a new holder | Confirmed | `repl_copy.state` became `lagging` |
| E15 | L3 | `raw` with a namespace containing `⟩; USE DB …; REMOVE TABLE victim; USE NS ⟨` | Confirmed | Returned `1`; `victim` table removed on the node |
| E16 | H1 | `node_ready` on six URL forms of the live node | Confirmed | `true` for `IP:port` and `http://IP:port`; `false` in microseconds for `ws://`, `wss://`, `localhost`, `http://localhost` |
| E17 | C1 | Three graph copies, two wiped, the third paused at the claim | Blocked | Needs the `GRAPH_COPIES=3` harness; sketch kept under C1 |
| E18 | M11 | Truncated import under a real TLS listener | Blocked | Needs TLS infra; the classifier is covered by E10 |

## Coverage map

From the architect pass's scenario-to-test mapping; "name" means the test was located by name, its body not read. Suites were not re-run in this review.

| Documented scenario / rule | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| Step 4 placement, weight, zones, draining, body rule | `pure.rs`: `placement`, `weight`, `zones`, `draining`, `body_rule` | homes, zone rule, the five refusals | `SET n = n + 1` not refused ([L8](#l8-api-surface-and-redundant-work)) |
| Step 4 lease, fenced, gap, already, divergent, atomic, range read, ack policy, one in flight, lag, TLS | `live.rs`: `lease`, `fenced`, `gap_already_divergent_atomic`, `range_read`, `ack_policy`, `one_copy_down`, `one_in_flight`, `lag_max`, `tls` (names) | step 4 scenarios | TLS covers `dial_wss` only; `node_ready` with `wss://` or a hostname untested ([H1](#h1-the-health-probe-rejects-hostnames-and-tls-urls)) |
| Step 5 modulo, dual, entry limit, paged reads, commit returns, queue order, key collision, cursor, fresh read, refill | `layout.rs`: `modulo`, `dual_grouping`, `entry_limit`; `layout_live.rs`: `commit_returns_and_queued_apply`, `queue_order_under_revive`, `item_table_collision_and_delete`, `cursor_and_fresh_read`, `empty_shard_refills_from_the_commit_set`, `refill_applies_commits_after_l0` (names) | queue semantics, refill, cursor | multi-chunk commit failure untested ([M2](#m2-a-multi-chunk-job-that-fails-on-a-later-chunk-strands-its-earlier-chunks)); jobs past 300 small docs untested ([H6](#h6-commit-chunking-past-256-items-costs-about-16-ms-per-item)) |
| Step 6–7 project, job release, serve | `project.rs`: `project_live` (body), `graph_not_acked_job` (body), `serve_holds` (name); `enqueue.rs`: `row_after_flush`, `cluster_down`, `one_claim` (bodies) | outcomes on real copies; release on a clean failure | crash between claim and release untested ([M4](#m4-a-graph_jobs-row-is-stranded-when-its-claimant-dies)); standby takeover never asserted ([H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)) |
| Step 8–9 router | `query.rs`: `merged_words`, `one_doc`, `exact_lookup`, `spread`, `failover`, `hedge`, `fresh_read`, `partial`, `pack_lag`, `graph_down`, `dropped_hit`, `postgres_down`, `map_reload` (names) | router outcomes incl. Postgres down | `one_doc` asserts elapsed < 3.5 s |
| recover 1–5 catch-up, snapshot stages, occupied lsn, hole, takeover | `recover.rs`: `catch_up`, `batch`, `wiped_trimmed`, `l0_before_export`, `source_too_low`, `occupied_lsn_holds_the_set`, `refused_copy`, `hole`, `fence_first`, `takeover`, `a_divergent_tip_is_quarantined` (names) | stage machine, fence-first, ack gate | whole-log reads only on tiny logs ([H4](#h4-whole-log-reads-on-the-claim-and-rebuild-paths)); slices over 64 MiB untested ([H5](#h5-catch-up-slices-are-bounded-by-count-and-exceed-the-websocket-message-cap)) |
| recover 7–8 divergence, shard repair | `recover.rs`: `behind_is_catch_up`, `common_point`, `extra_row_gone`, `lost_before_remove`, `hole_skipped`, `version_mismatch`, `schema_drift`, `rejected_after_rebuild`, `shard_divergent`, `queued_takeover`, `acked_copy_gone` (names) | detect, rebuild, ladder, refill not sibling | a refusal on replay untested ([M6](#m6-a-catch-up-refusal-never-enters-the-refused-repair-ladder)); wiped majority with a silent survivor untested ([C1](#c1-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference)) |
| recover 9 retention | `recover.rs`: `retention`, `retention_cap`, `refill_after_trim`, `the_log_size_alert`, `rows_that_differ_are_found_and_rebuilt` (names) | trim rules on ≤ 100 entries | ranges past a few thousand entries untested ([H7](#h7-retention-never-lands-past-the-400-ms-maintenance-bound)); `_layout_commit` on graph sets untested ([M1](#m1-the-commit-queue-is-never-trimmed-on-a-graph-commit-set)) |
| Step 11 monitor, step 12 third node, step 13 graph copies | `monitor.rs`: `monitor_states`, `sweep`, `one_monitor`, `down_skips`, `red` (bodies); `third_node.rs`: all nine scenarios (bodies); `graph_copies.rs`: `majority_ack`, `no_lost_ack`, `divergent`, `short_of_ack`, `quorum_wait`, `fresh_read` (bodies) | states, health, rendezvous, replacement, ack 2 of 3, `lost` re-run | a stale writer writing copy state untested ([M3](#m3-copy-state-writes-are-not-lease-guarded)) |

**Rules with no test located:** reply and error classification by text ([M5](#m5-guard-replies-are-recognised-by-substring-in-any-statement-error), [L1](#l1-router-error-classification-ejects-nodes-on-link-words)); degenerate `ack` / `shard_count` rows ([M8](#m8-degenerate-map-rows-ack-nothing-or-panic)); the HTTP import classifier ([M11](#m11-the-snapshot-transport-trusts-its-temp-file-and-a-truncated-import)); `quote_ident` with `⟩` ([L3](#l3-identifiers-and-http-headers-take-map-rows-unescaped)); a `joining` copy never a source; catch-up refusal on replay ([M6](#m6-a-catch-up-refusal-never-enters-the-refused-repair-ladder)).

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

- [scale.md — Protocol](../scale.md#protocol): "requests multiplexed" is not what `Conn::gate` does ([M9](#m9-one-gate-per-node-connection-and-no-dial-or-request-timeout)); name the SDK's 64 MiB message cap once it is set explicitly ([H5](#h5-catch-up-slices-are-bounded-by-count-and-exceed-the-websocket-message-cap)).
- [scale.md — Log retention](../scale.md#log-retention): say whether `_layout_commit` on a graph set is trimmed before step 14 ([D2](#d2-trim-the-commit-queue-on-graph-sets-before-step-14)); the age cut is a field scan until it is rewritten ([H7](#h7-retention-never-lands-past-the-400-ms-maintenance-bound)).
- [scale.md — Writer takeover / Restore, case by case](../scale.md#restore-case-by-case): add "a majority wiped, the last copy silent" ([C1](#c1-a-silent-survivor-of-a-wiped-graph-majority-is-rebuilt-from-an-empty-reference), [D1](#d1-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority)); "Copy state is written by that wiki's writer" needs the lease predicate to be true ([M3](#m3-copy-state-writes-are-not-lease-guarded)).
- [scale.md — Write path](../scale.md#write-path) step 1: "nothing is sent to a shard" holds for one-chunk jobs only until [M2](#m2-a-multi-chunk-job-that-fails-on-a-later-chunk-strands-its-earlier-chunks) lands; `Layout::write`'s own "a larger job is several entries … the shards apply once" is not in the design.
- [recover.md step 3](./recover.md#3-occupied-lsn) and [step 4](./recover.md#4-hole): the resource-error list is a substring list that misses the engine's own texts ([H3](#h3-engine-and-io-errors-are-classified-as-body-rejections)); [step 5 Done](./recover.md#5-takeover): `unseen_since` is not reset as described ([L6](#l6-small-concurrency-hardening)).
- [divergence.md step 2](./divergence.md#2-detect): "walking down from `tip`" — the code reads the whole log first ([H4](#h4-whole-log-reads-on-the-claim-and-rebuild-paths)); when `report_lost` fails, `lost` is never called, which the doc does not contemplate.
- [README — Running `venus-graph serve`](./README.md#running-venus-graph-serve): "stands by for … any writer lease that expires" is not implemented ([H2](#h2-serve-never-reclaims-a-writer-lease-and-opens-layouts-before-the-router-and-monitor)); `REPL_TLS_CA` "empty uses the default web PKI roots" is false ([H1](#h1-the-health-probe-rejects-hostnames-and-tls-urls)).
- [plan.md step 13 Non-goals](./plan.md#non-goals): "the hook restores from backup, then re-runs fixture jobs" — `GraphOwner::rebuild` is a no-op until step 14 (only `lost` re-queues).
- [scale.md — Guarded write / Body rule](../scale.md#guarded-write): the invariant "same result when applied twice" is enforced only for the five listed forms ([L8](#l8-api-surface-and-redundant-work)).
- [plan.md step 6](./plan.md#6-step-project): add `block_id` validation and an attempt cap to the "failure that would repeat" rule ([L4](#l4-a-bad-heading-block-id-panics-and-a-repeating-job-error-is-not-known)); [step 7](./plan.md#7-step-enqueue): a crashed claimant's row is not reclaimable ([M4](#m4-a-graph_jobs-row-is-stranded-when-its-claimant-dies)).

## Escalation

The security lens found more than a couple of real vulnerability classes rather than robustness gaps — reply and error classification by text at the SurrealDB boundary ([H3](#h3-engine-and-io-errors-are-classified-as-body-rejections), [M5](#m5-guard-replies-are-recognised-by-substring-in-any-statement-error)), unguarded copy-state writes from a stale writer ([M3](#m3-copy-state-writes-are-not-lease-guarded)), and injection sinks at the map and API boundaries ([L3](#l3-identifiers-and-http-headers-take-map-rows-unescaped), [L8](#l8-api-surface-and-redundant-work)). The trust boundary that changed most with steps 10–13 is the one between SurrealDB replies and the writer's state machine; this target should be escalated to `security-audit-review`, with taint tracking from `SendError` and `parse_reply` through `classify` to `repl_copy.state`, once H3 and M5 are fixed so the audit reviews the variant-based classifier rather than the substring one.

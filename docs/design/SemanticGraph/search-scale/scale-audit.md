# Search cluster audit: design, code, and security

This audit is the merged record of the reviews of the search cluster, and of the findings the fix run recorded in [scale-audit-refindings1.md](./scale-audit-refindings1.md): the design in [scale.md](../scale.md) and its subplans ([plan.md](./plan.md) steps 1–13, [recover.md](./recover.md), [divergence.md](./divergence.md)), every source file of [surrealastic](../../../../crates/surrealastic/src) and [venus-graph](../../../../crates/venus-graph/src), and the code that plan steps 12 and 13 added. Three passes covered scale.md and the whole system: the first (2026-12-04) read the system as one whole for limits that show up only at scale, per-file performance problems, and invalid, oversized, or wrongly marshalled inputs; the second (2026-12-04, `design-code-review`) and the third (2026-12-05, `design-code-review-v2`, run blind without reading the other two) reviewed scale.md against the code with three role passes each. The step reviews of plan step 12 (the third node and placement, 2026-12-04) and step 13 (graph copies, 2026-12-04) are merged in as well. All findings are merged here: identical findings are one issue, every step, fix, and test of each review is kept, and the four decisions already taken keep their status. The reviews stay on record as [scale-audit-pass1](./scale-audit-pass1.md) (the first pass, as this file stood before the first merge), [scale-audit-skilled](./scale-audit-skilled.md), [scale-audit-v2](./scale-audit-v2.md), [third-node-issues](./third-node-issues.md), and [graph-copies-review](./graph-copies-review.md). The mapping from their ids to this file's is in [Merged issue index](#merged-issue-index).

**Scope.** Steps 1–13 are shipped. Step 14 (archive, nightly export, point-in-time restore, `rebuild` from backup) and step 15 (split, epoch rebuild, trigger) are not started and are not reviewed as bugs; where live code has a seam for them (`shard_count_next` dual apply, `trim_graph`, `flip_epoch`, `REPL_ARCHIVE_URL`) only what runs today is judged. `serve` consuming `graph_jobs` rows without reading markdown is by design (the extraction board is next).

**Method.** Static read in the first two passes; the third ran 18 edge-case experiments written as scratch tests against the `graph` profile and removed afterwards (the three source files that carried in-module scratch tests were restored to their recorded byte sizes and the working-tree diff hash re-checked). The repo's own live suites were **not** re-run in any pass; the step 12 and 13 scenarios passed when those steps landed (`cargo test -p venus-graph --test third_node`, `--test graph_copies --features fault`). Findings already closed in [steps-1-9-issues](./steps-1-9-issues.md), [recover-spec-review](./recover-spec-review.md), and [monitor-issues](./monitor-issues.md) are not repeated. Rechecked and found clean: the guarded script, its bound parameters, its check order and transaction; lane ordering and one entry in flight per copy; the occupied-lsn and hole paths for genuine rejections; the refused ladder for live writes; takeover's read set size, fence storage, reference election, and fence-first ordering; the snapshot slot, `L0`, import, and lease-fenced switch; catch-up fence handling, prefix checks, and one job per lane; refill paging by key; retention floors, pins, and arithmetic; `_layout_rids` shrink semantics; build slot ordering; placement rules, rendezvous homes, replacements after the delay, removal gated on successors being `in_sync`, monotonic `repl_node_seq` ids, zone rule, and id reuse; the five step 13 fixes listed in plan.md (majority read set size, catch-up divergence check, `is_commit_set`, repair source, relation `in`/`out` import); the monitor state transitions and lease guard; router eligibility, candidate choice, hedge, failover, and RAII; the position sweep; lease claim, renew rules, and the one-statement claim; parameterised Postgres (every data value in [store.rs](../../../../crates/surrealastic/src/store.rs) is a bound parameter); `switch_copy_databases`; rendezvous scoring; `accept_sql`'s five refusals; Venus input validation (`doc_id`, `literal()`, `accepted_rid`); `Body::append` parameter renaming; `Unsettle::drop`; the lock discipline in `Writer::write`'s issue path; the record bounds in `journal.rs`; `fault` feature gating; no secrets in error text.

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

**Progress (2026-12-23).** Open: H20 (covers R-D1), M15, M26–M33, L11, L13, L15, L17, L21–L26, L28–L35. In progress: H11, M12. Done: C1–C3, H1–H10, H12–H19, M1–M11, M13–M14, M16–M25, L1–L10, L12, L14, L16, L18–L20, L27. Accepted: L36 (the machine, not a code fix). Parked: M15 (deferred to plan step 15 by its own fix). Decisions taken: D1–D21 (D7 and D13 taken by hand on 2026-12-13; D17–D19 taken by hand on 2026-12-21 from [scale-audit-refindings1.md](./scale-audit-refindings1.md); D20 and D21 taken as auto-takeable on 2026-12-23 by [scale-audit-rereview1.md](./scale-audit-rereview1.md)). Open decisions: none. Verification experiments: 15 confirmed, 1 disproved, 2 blocked. The findings of the fix run that no earlier issue covered are issues of this file; the ledger stays in the refindings file. The follow-up rereview of wave 14 is [scale-audit-rereview1.md](./scale-audit-rereview1.md).

## Domain context profile

| Dimension | Derived from doc & code |
| --- | --- |
| **System archetype** | A library (`surrealastic`) embedded in the `venus-graph` process that turns stock SurrealDB servers into a fenced, log-replicated, rendezvous-placed cluster, with Postgres as an off-data-path control plane. Four in-process roles: Writer (lease `writer:{ws}`, lsn issue, per-copy lanes, catch-up, snapshot, repairs, retention, placement), Layout (commit set plus shard sets, apply queue, pump, refill, probe loop, node watch), Router (read path), Monitor (lease `monitor`, node state). Venus is the owner: bodies, items, `Owner` hooks. |
| **Unit of work & scarce resources** | One job → `Layout::write` → one commit-set entry plus one entry per shard (each ≤ 256 items / 4 MiB; every item body is stored twice on a graph copy: once in `_repl_log.body` on the `_layout_item` upsert, and once in `_layout_item.body`. `_layout_commit.items` keeps `(key, item, tag, rids, delete)` (D7)). One read → per-shard query (hedge or failover) plus one hydrate read. Scarce: RocksDB disk (1 GB container cap, 64 MB block cache), process memory, one WebSocket per node per process, Postgres pool, 2 build slots per node, the two leases. Grows: graph `_repl_log` (untrimmed in `serve` until step 14, by design), `_layout_commit`, the in-memory shard queue, the SDK's 64 MiB inbound WebSocket message cap (a hard limit the design never names). |
| **Trust boundaries & actors** | Venus → `Layout::write` / `Writer::write` (`Item`, `Body`; `rids` unvalidated in the crate); operator env → `Config::from_env` (zero and garbage accepted); Postgres map rows (`repl_node.url`, `repl_set.namespace/database/copies/ack`, `layout_db.shard_count`, no CHECK constraints); SurrealDB replies and error text, classified by substring (`guard::classify`, `link::{transient_message, resource_message}`, `router::fail_kind`, `monitor::probe_node`) and parsed by a custom display parser; HTTP export/import on a hand-written client; the sidecar's `graph_jobs` rows; user `@@` text interpolated into a string literal. |
| **Dev-vs-production delta** | Loopback `IP:port` URLs and node ids `0,1,2,4,5` seeded on every `serve`; zone = node id; plaintext in dev vs `wss://` in production; one workspace; everything on one host hides the shared-connection and request-latency costs; `docker pause` stands for a black-holed peer; Postgres clock for `lease_until` and `state_at`, local clock for the lease check. |
| **Stateful entities & knobs** | `repl_copy.state` (joining, in_sync, lagging, refused, failed with a reason), `repl_node.state` (up, suspect, down, draining, removed), per-shard `Pending` queue, `_layout:cursor`, snapshot stages, build slots, leases with `raise_fence`, `graph_jobs`, router map and 5 s ejections, retention pins. Knobs: lease 10 s / renew 3 s, `REPL_ENTRY_DOCS` 256, `REPL_ENTRY_BYTES` 4 MiB, `REPL_LAG_MAX` 64 / 1 s, `REPL_CATCHUP_BATCH` 500, `REPL_LOG_RETAIN` 1M / 24 h, `REPL_LOG_ALERT` 5M, `REPL_VERIFY_MS` 30 s, `REPL_PROBE_MS` 1 s, `REPL_DOWN_MS` 10 s, `REPL_SWEEP_MS` 30 s, `REPL_REALLOCATE_DELAY_MS` 60 s, `REPL_MAX_BUILDS_PER_NODE` 2, `SEARCH_SHARD_TIMEOUT_MS` 2 s, `SEARCH_HYDRATE_MS` 100, `GRAPH_COPIES` 1 or 3; code constants `PROBE_DIAL` 400 ms, `SOURCE_WAIT` 8 s, `IO_TIMEOUT` 120 s per read. |

---

## Decisions

Decisions to make before implementing the fixes that depend on them. D1–D4 were taken on 2026-12-04, D5, D6, D8–D12, D14–D16 on 2026-12-06, and D7 and D13 on 2026-12-13, each the recommended option; they keep that status, and the fixes below follow those choices. D17, D18, and D19 were taken by hand on 2026-12-21, from the refindings of the fix run: D17 as option 3, D18 and D19 as option 1. D20 and D21 were taken as auto-takeable on 2026-12-23, from the rereview of wave 14. Decision gate (criteria C1–C7, skill v2.2): 13 auto-takeable, 3 needs-human (D4, D7, and D13 taken by hand). D17–D19 were taken by hand and were not run through that gate. D20 and D21 passed the gate and were taken with the recommended option. No decision is open. Rule ids `Rn` refer to the rule register `.review-work/scale-audit/01-rules.md`, built from the documents as of commit 8a10fb52 (before the decisions landed; its last column records what each decision changed); the option notes and both matrices are in `.review-work/scale-audit/05-decisions.md`.

| # | Question | Options | Issue | Verdict | Status |
| --- | --- | --- | --- | --- | --- |
| [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) | What happens to a tip lsn whose outcome is unknown after transport errors? | **Taken:** keep it occupied and resend the same body until ack. Closed: convert it to a `hole`; roll the head back and reissue the lsn | [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there) | auto-takeable | 🟢 Taken |
| [D2](#d2-who-checks-a-body-read-back-from-a-peer) | Who checks a body read back from a peer's `_repl_log` before it is replayed? | **Taken:** the writer. Reserved tables are off limits, and a digest of the log row is compared at replay. Closed: the guard alone | [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist), [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) | auto-takeable | 🟢 Taken |
| [D3](#d3-is-a-job-larger-than-one-entry-one-unit) | Is a job larger than one entry one unit, or may its committed chunks stand alone? | **Taken:** fan out each chunk as it commits, and split at document boundaries. Closed: whole-job fan-out | [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | auto-takeable | 🟢 Taken |
| [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) | How much maintenance traffic shares the socket that carries live entries? | **Taken:** a per-node pool, and maintenance reads on their own sockets. Closed: one socket per (node, database) | [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads), [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) | needs-human (C1) | 🟢 Taken |
| [D5](#d5-what-bounds-a-peer-supplied-fence) | What bounds a fence a copy reports to a claim? | **Taken:** refuse to raise the lease fence past `current + 1 << 20` and fail the claim; bound `Moved` per copy by `REPL_DOWN_MS`. Closed: raise without bound and rely on the operator (today) | [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | auto-takeable | 🟢 Taken |
| [D6](#d6-when-a-shard-body-is-refused-by-every-copy) | When every copy of a shard refuses the same body, skip it or hold the shard? | **Taken:** park the commit in a dead-letter list per shard, mark the set yellow with the reason, keep applying later commits. Closed: hold the shard's queue and retry with backoff | [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | auto-takeable | 🟢 Taken |
| [D7](#d7-store-each-item-body-once-on-the-commit-set) | Store each item body once on the commit set? | **Taken:** keep `_layout_commit.items` without the body and read it from the commit's `_repl_log` row. Closed: keep the body in both tables (today) | [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | needs-human (C1) | 🟢 Taken |
| [D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) | When a graph majority reads empty at a claim and the one copy that still holds history is silent, keep it or let the divergent-copy rule rebuild it from the empty reference? | **Taken:** quarantine the survivor for the operator (`failed` with reason `survivor`, never rebuilt). Closed: keep today's behaviour and document it | [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference) | auto-takeable | 🟢 Taken |
| [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) | Trim `_layout_commit` on a graph commit set before step 14 archives `_repl_log`? | **Taken:** trim it by its own floor now; `_repl_log` waits for step 14. Closed: keep both until step 14 and fix the doc | [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | auto-takeable | 🟢 Taken |
| [D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true) | What should `Layout` and `serve` do once `writer.is_stopped()` is true? | **Taken:** exit `Layout` tasks on `is_stopped()`, drop the dead layout in `serve`, and reconcile/re-claim periodically. Closed: only exit tasks on `is_stopped()` and keep the dead layout until restart | [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease), [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything) | auto-takeable | 🟢 Taken |
| [D11](#d11-where-does-the-graph-quorum-wait-happen-on-restart) | Where does the graph quorum wait happen on restart? | **Taken:** start router and monitor first **and** gate writes on an unfinished quorum. Closed: keep `Layout::open` blocking; only reorder `serve` startup | [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything) | auto-takeable | 🟢 Taken |
| [D12](#d12-should-draining-remove-a-copy-when-no-spare-zone-exists-to-preserve-setcopies) | Should draining remove a copy when no spare zone exists to preserve `set.copies`? | **Taken:** refuse removal (keep the copy on the draining node and warn) unless forced via `remove_node`. Closed: remove the copy anyway as long as `ack` copies remain `in_sync` | [H17](#h17-draining-below-copies-zones-silently-shrinks-redundancy) | auto-takeable | 🟢 Taken |
| [D13](#d13-how-should-a-joining-copy-at-applied_lsn--0-be-filled) | How should a `joining` copy at `applied_lsn = 0` be filled? | **Taken:** snapshot when `to > REPL_CATCHUP_BATCH` (and whenever a `joining` copy's source is past 0), replay below that. Closed: keep replay-until-trimmed and update the docs | [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish) | needs-human (C1) | 🟢 Taken |
| [D14](#d14-when-does-ack-move-from-1-to-2-as-copies-join) | When does `ack` move from 1 to 2 as copies join? | **Taken:** keep `ack` at 1 until 2 copies are `in_sync`, then promote `ack` to 2. Closed: raise `copies` and `ack` together and accept write stalls during join | [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish) | auto-takeable | 🟢 Taken |
| [D15](#d15-which-copies-count-toward-a-takeover-quorum-when-ack--1) | Which copies count toward a takeover quorum when `ack > 1`? | **Taken:** non-`joining` copies with a `_repl:state` row; fall back to empty only when all `copies` answer empty. Closed: any non-`joining` copy (exclude `joining` only) | [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference) | auto-takeable | 🟢 Taken |
| [D16](#d16-how-does-lost-tell-serve-which-docs-to-re-project) | How does `lost` tell `serve` which docs to re-project? | **Taken:** read item ids from `_layout_commit:{common+1}..` on the divergent copy and merge into `graph_jobs.dirty_doc_ids`. Closed: encode doc ids into `Entry.tag` | [M22](#m22-lost-cannot-re-run-the-lost-docs-in-production) | auto-takeable | 🟢 Taken |
| [D17](#d17-what-a-claim-does-when-the-only-data-holding-copys-state-read-is-missed-while-empty-joining-copies-answer) | What a claim does when the only data-holding copy's state read is missed while empty `joining` copies answer | **Taken:** both halves — an empty copy is not a member until a fill gave it rows, and a claim does not conclude `restarted` while a live member's read timed out. Closed: either half alone | [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies) | taken by hand | 🟢 Taken |
| [D18](#d18-should-a-node-answer-database-does-not-exist-or-should-the-routers-read-script-check-the-database-itself) | Should a node answer "database does not exist", or should the router's read script check the database itself? | **Taken:** `--strict` on the six SurrealDB compose services and in the deployment's unit. Closed: a `_repl:state`-exists check at the head of the router's read script | [M33](#m33-the-compose-nodes-run-without-strict-mode-and-a-read-of-a-dropped-database-answers-empty) | taken by hand | 🟢 Taken |
| [D19](#d19-the-dev-shapes-seeding-rule-and-a-warning-for-copies--2) | The dev shape's seeding rule, and a warning for `copies = 2` | **Taken:** keep the literal seeding rule and document that the first graph node is joined before the first `serve` start. Closed: no non-dev node in any pool. The even-`copies` warning stays as L4's Fix left it | [L27](#l27-the-dev-shapes-seeding-rule-and-copies--2) | taken by hand | 🟢 Taken |
| [D20](#d20-when-a-shard-waits-in-rebuild_waiting-what-health-does-the-set-report) | When a shard waits in `rebuild_waiting`, what health does the set report? | **Taken:** yellow, with the reason, as a parked shard is. Closed: red; leave the wait in the log | [M27](#m27-a-shard-waiting-in-rebuild_waiting-is-not-a-health-signal) | auto-takeable | 🟢 Taken |
| [D21](#d21-what-bounds-a-send-or-a-read-on-an-already-open-socket) | What bounds a send or a read on an already-open socket? | **Taken:** the 8 s bound a lane send and a dial already use. Closed: 400 ms; 120 s | [M32](#m32-reads-and-writes-on-an-open-socket-to-a-paused-node-are-unbounded) | auto-takeable | 🟢 Taken |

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

**What each option touches.** o1 (taken): restores R68; strengthens R36, R37, R38, R64; amends nothing. o2: contradicts R36 and R68 (a hole while a copy may hold the body) — dropped. o3: contradicts R38, R64, R8 (a second body under a body still on a copy) — dropped.

**Taken (2026-12-04).** Keep the lsn occupied and resend the same body until ack. A transport miss on a sent lane is an unknown outcome, not a rollback. `settle_short` already does this for the short-of-ack case, so no new state is added. The caller waits, then gets `Ok`. Closed: converting the lsn to a `hole`, and rolling the head back.

**Impact.** Safety: removes a silent divergence that no later check detects. Availability: a write with an unknown outcome holds the set's gate for the length of the resend loop instead of returning an error at once. D2's digest is the second line for the copies that already hold the first body.

**Auto-take verdict:** auto-takeable — o1 restores R68 and strengthens R36, R37, R38, R64; a transport miss is never a rollback. No interface change; compatible with D2 and D6; recover.md steps 3–4 strengthened, not amended. Evidence: R36, R37, R38, R64, R68. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D2. Who checks a body read back from a peer

**In one sentence.** A body read from a copy's `_repl_log`, or from an export, is data from a peer until the writer has checked it: the replication tables are off limits to it, and the log row carries a digest the guard compares when a body is replayed or resent.

**Surrounding context & data flow.** Catch-up reads `_repl_log` rows from a source copy and rebuilds each body with `Body::from_logged`, which applies no builder checks; the only gate before `link::apply` is `accept_sql`, a denylist of four patterns. The body is spliced into the guarded script before `UPDATE _repl:state`, so a body of `DELETE _repl:state` makes the trailing update match nothing: the copy reports position 0, the next entry answers `gap at 0`, and catch-up restarts from 1 onto the same row. A snapshot export is root-executed SurrealQL from the source node, posted by `http::import` with the root credentials.

**What each option touches.** o1 (taken): strengthens R8, R10, R12; adds to R11; `_repl_log` gains `digest` (an additive field). o2: touches no rule; leaves [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist) and [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) open.

**Taken (2026-12-04).** The writer checks a body read back from a peer before it is replayed. Reserved tables (`_repl`, `_repl_log`, `_layout*`) may not appear in a replayed statement. The `define()` head rule applies to logged DDL. `_repl_log` stores a digest of its body, and the guard's `already` branch compares it. Closed: leaving the check to the guard alone.

**Impact.** One digest per log row (about 32 bytes). A stricter replay gate can refuse an entry an older release wrote, and that copy goes to `refused` rather than skipping the entry.

**Auto-take verdict:** auto-takeable — o1 strengthens R8, R10, R12 and adds to R11; the `digest` field is additive (C2). Evidence: R8, R10, R11, R12. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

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

**What each option touches.** o1 (taken): adds per-entry fan-out; strengthens R32; R31 holds per entry. o2: touches no rule; [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) stays.

**Taken (2026-12-04).** Fan out each chunk as soon as it commits, and cut chunks at document boundaries. Pre-validate the whole job (key collision, document ids) before the first chunk. Search may sit one chunk behind the graph, which the design already allows. Closed: holding fan-out until every chunk of the job has committed.

**Impact.** `Layout::write` changes shape: the chunk loop and the fan-out interleave. `lag()` is truthful during a multi-chunk job, not only after it.

**Auto-take verdict:** auto-takeable — o1 adds per-entry fan-out and strengthens R32; R31 holds per entry. Evidence: R31, R32; the step 6 "Entry limit" scenario. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D4. How much maintenance traffic shares the live socket

**In one sentence.** The socket that carries live entries carries only small guarded writes; catch-up reads, refill page reads, `_layout_commit` pages, retention, the row verify, and router reads move to maintenance sockets, and the lane's timeout starts when the query is sent, not when the job is dequeued.

**Surrounding context & data flow.** `Cluster::conns` holds one `Conn` per node per process, and every query function holds `conn.gate` across its await because each script starts with `USE NS … DB …`, which is per-connection session state. All of a process's writers and the router share that `Cluster`. A refill's page writes for wiki A, a catch-up read for wiki B, and a `Layout::open` page read all queue on the same gate as wiki C's live entry and its `@@` read. The lane's 8 s timeout counts the gate wait; a router read timeout calls `drop_node`, which disconnects the socket the writer lanes use.

**What each option touches.** o1 (taken by hand): amends R40 at level 1 (the transport rule: one multiplexed connection becomes a gated live connection plus a maintenance pool); strengthens R43. o2: amends R40 too.

**Taken (2026-12-04).** A per-node pool of a few sockets, and a strict split. Live entries stay alone on the gated socket. Catch-up reads, refill page reads, `_layout_commit` pages, retention, the row verify, and router reads use maintenance sockets. The lane's timeout starts when the query is sent, not when the job is dequeued. The per-node throughput bound is stated in scale.md. Closed: one socket per (node, database).

**Impact.** One more dial per node for the maintenance socket, which `maint_conns` already dials. The router no longer drops a writer's socket on a read timeout. An entry no longer times out before it is sent, which removes that trigger of C1.

**Auto-take verdict:** needs-human (C1) — o1 amends R40 at level 1: the transport rule itself changes. Taken by hand on 2026-12-04, which is the right path for a design change. Evidence: R40, R43. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D5. What bounds a peer-supplied fence

**In one sentence.** A claim that meets a stored fence above its own raises the lease fence only up to a bounded distance; a copy that reports a fence near `i64::MAX` fails the claim instead of bricking the lease.

**Surrounding context & data flow.** `fence_read_set` reads `_repl:state.fence` from each copy; a value above the claim's fence becomes `StoredFence`, and `Cluster::claim_with` → `fence_past` → `store::raise_fence` sets the lease fence to `GREATEST(fence, stored) + 1` with no ceiling. The fence is monotonic. One corrupted or malicious copy in the read set can push the lease to `i64::MAX − 1`; the next holder change then overflows `fence + 1` in `claim_lease` and every later claim errors until an operator edits Postgres. The same loop re-reads a copy that reports a moved `applied_lsn` with no sleep and no iteration bound, so a copy that never settles holds `Layout::open` forever.

**Options.**

- **Raise only past a bounded distance (`current + 1 << 20`) and fail the claim with an error otherwise; bound `Moved` per copy by `REPL_DOWN_MS`, then treat the copy as unseen (recommended).** A genuine Postgres restore from an old backup (recover review L8) still passes; a hostile number needs an operator.
- **Raise without bound (today).** Simple, and one bad copy can make the wiki's lease unclaimable.

**What each option touches.** o1 (taken): strengthens R51; adds to R17 (a moving copy is unseen after `REPL_DOWN_MS`). o2: keeps the letter of R51; a corrupt copy can brick the lease ([H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever)).

**Taken (2026-12-06).** Refuse to raise the lease fence past `current + (1 << 20)` (and past `i64::MAX − 1`): the claim fails with a clear error and the lease is left alone. A copy that keeps reporting a moved `applied_lsn` is bounded by `REPL_DOWN_MS` per copy, then treated as unseen, as `admit_unseen` does. No design rule bounds the raise today, and a genuine Postgres restore from an old backup still passes. Closed: raising without bound.

**Impact.** None in normal operation; a clear error path for a corrupt copy.

**Auto-take verdict:** auto-takeable — o1 strengthens R51 (a bounded raise) and adds to R17; no interface change; a restore from an old backup still passes. Evidence: R17, R51. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D6. When a shard body is refused by every copy

**In one sentence.** A shard entry that both copies refuse is parked with its reason and the shard keeps applying later commits, instead of being re-sent every 200 ms forever behind the shard's whole queue.

**Surrounding context & data flow.** `Writer::write` returns `Err` when every copy rejects a body and the lsn is the tip (the design's "every copy refusing the same body … the caller receives the error"). For a shard set the caller is the layout's pump, not Venus: `apply_group` returns `Err`, the commit stays queued, and the 200 ms pump re-sends it indefinitely; later commits queue behind it; `lag()` grows; `min_commit` reads answer `behind`. After the age limit the shard is refilled from `_layout_item`, and the refill writes the same body through `run_body` and fails the same way.

**Options.**

- **Park the commit in a dead-letter list per shard, mark the set yellow with the reason, keep applying later commits (recommended).** Word search lacks that item until an operator acts, and the condition is visible.
- **Hold the queue and retry with backoff.** "Search is behind or equal" holds for the item, but the whole shard is behind for as long as the body is refused, and nothing surfaces it.

**What each option touches.** o1 (taken): adds shard parking after R28's hole rule; adds to R33, R86. o2: touches no rule; the whole shard stays behind ([M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)).

**Taken (2026-12-06).** Park the commit in a per-shard dead-letter list, mark the set yellow with the reason in `repl_copy.reason`, keep applying later commits, and back the pump off when it repeats; the refill skips a parked item and records it. This is the design's own rule for a body every copy refuses (a `hole`: successors keep their lsns), applied to a shard, with visibility. scale.md's write path gains one sentence: word search lacks that item until an operator acts. Closed: holding the shard's queue and retrying with backoff.

**Impact.** One new per-shard list and one reason column value; the refill skips a parked item.

**Auto-take verdict:** auto-takeable — o1 adds shard parking after the design's own `hole` rule (R28) and adds to R33, R86; contradicts nothing; compatible with D1, D3, D9. Evidence: R28, R33, R86. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D7. Store each item body once on the commit set?

**In one sentence.** Until step 14, `_layout_commit.items` on a graph commit set keeps `(key, item, tag, rids, delete)` without the body, and a refill or replay reads each key's body from the commit's `_repl_log` row, instead of storing every item body in both tables.

**Surrounding context & data flow.** `push_item` binds the body into the `_layout_item` upsert and `push_manifest` binds it again into the `_layout_commit` row; both statements are the commit entry, so `_repl_log` carries the body a third time ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)). The log already holds every version of every body. A refill (`ItemPages::next`) or a replay that needs the body of key K at commit C reads `_repl_log:C`: one read per commit, paged.

**Options.**

- **Keep `_layout_commit.items` without the body and read the body from the commit's `_repl_log` row (recommended).** The log already holds every version. Removes one of the four copies on disk and one in the log (25 %). Costs one read per commit on refill.
- **Keep the body in both tables (today).** One less read on refill, 25 % more disk and a larger log.
- **Make `_layout_item` a projection of `_layout_commit`** (a later design change, if the per-commit read is too slow): drops the `_layout_item` upsert's copy from the log.

**What each option touches.** o1 (taken): amends R62 at level 1 (the documented `_layout_commit.items` shape) and couples the `_repl_log` and `_layout_commit` floors. o2: touches no rule (status quo).

**Taken (2026-12-13).** `_layout_commit.items` is `(key, item, tag, rids, delete)` without `body`. A refill or a replay reads the body of key K at commit C from `_repl_log:C`, from the `_layout_item` upsert in that entry. A queue row that still stores `body` is read as stored. The log floor must not pass the oldest `_layout_commit` row, because that row's bodies live in the log. On a search commit set retention deletes `_repl_log` only through that queue floor; a claim that has not read the shard cursors leaves the log in place. Until step 14 a graph commit set does not trim `_repl_log` and D9's queue floor is lower, so a retained queue row's log row is still there. scale.md's item table and log retention say so. Closed: keeping the body in both tables.

**Impact.** One less copy of each item body on disk and one less inside the log. A refill of a commit still in the queue reads that commit's log row. Nothing on the live write path.

**Auto-take verdict:** needs-human (C1) — o1 amends R62 at level 1, the documented `_layout_commit.items` shape, and couples the two retention floors; with D9 taken the queue is bounded, so the saving is no longer urgent. Taken by hand on 2026-12-13. Evidence: R59, R60, R62. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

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

**What each option touches.** o1 (taken): strengthens R1, R20, R66; adds a `survivor` reason to R29 and R53 (additive) and a restore-table row. o2: touches no rule; the last acked copy is deleted ([C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)).

**Taken (2026-12-06).** Quarantine the survivor. When `restarted` is set for a commit set, any configured copy outside the read set whose Postgres `applied_lsn` is above 0 is marked `failed` with the new reason `survivor` the moment it answers; it is never a write target, catch-up source, or rebuild target, and the writer logs one line telling the operator how to export it. The set runs on the empty majority as today. With D15 and D11 taken this case is mostly prevented at the claim; the quarantine remains the guard for a claim that legitimately restarted at 0 and a copy that later shows up with data. scale.md's restore table gains the row. Closed: keeping today's behaviour.

**Impact.** Safety over automatic recovery for a rare double fault; no change to the quorum rule, the fence rule, or the live write path. Step 14's backups make the quarantine less critical but do not remove the case (a restore point older than the lost edges). Unchanged: Divergent copy handling in every other case ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) is about recognising the reply, not what to do with it).

**Auto-take verdict:** auto-takeable — o1 strengthens R1, R20, R66 and adds a `survivor` reason (R29, R53, additive) and a restore-table row; compatible with D15, D11, D16. Evidence: R1, R20, R29, R53, R66. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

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

**What each option touches.** o1 (taken): restores R60, R61; amends R70 at level 2, which already contradicted R60. o2: contradicts R60 — dropped.

**Taken (2026-12-06).** Split `retain`'s early return: on a graph commit set, `_layout_commit` is trimmed by its own floor (the lowest shard cursor, bounded by `REPL_LOG_RETAIN` / `REPL_LOG_RETAIN_SECS`) and counted in `alert_log_size`, while `_repl_log` stays whole until step 14's archive. This is what scale.md's Log retention already says; the recover.md step 9 sentence that `serve` does not trim graph commit sets narrows to `_repl_log`. Closed: keeping both until step 14.

**Impact.** Halves the unbounded growth of every graph volume in `serve`; no operator-visible change otherwise. Unchanged: the `_repl_log` floor, pins, and the step-14 archive seam.

**Auto-take verdict:** auto-takeable — o1 restores R60 and R61 and amends R70 at level 2 only, a line that already contradicted R60; o2 contradicted R60 and is dropped. Amendment: the recover.md step 9 sentence (landed 2026-12-06). Evidence: R59, R60, R61, R70. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D10. What should `Layout` and `serve` do once `writer.is_stopped()` is true?

**In one sentence.** Once a writer's lease has moved to another process, the old `Layout` in `serve` should notice, stop every background task, throw itself away, and let `serve` try to claim that workspace again later — instead of keeping a dead layout alive running placement and probes against Postgres and SurrealDB until restart.

**Surrounding context & data flow.** Two mechanisms protect the cluster: the **fence** protects the data log (copies reject guarded writes from a lower fence), while the **lease** protects the Postgres map (`repl_copy.state`, membership) and out-of-band `REMOVE DATABASE` drops. When P2 takes `writer:{ws}` from P1, P1's `spawn_renew` (or a `Fenced` reply) sets `Writer.stopped = true`. Every *data* path checks `stopped`, so writes stop — but `Layout` has its own `stop` flag set only in `Drop`, and `serve` keeps `held` layouts alive forever without checking `is_stopped()`.

| Dead layout task | Today after `writer.stopped = true` | Outcome |
| --- | --- | --- |
| `pump` | `writer.write(shard)` → `writer stopped` every 200 ms | Harmless spin while queue is non-empty |
| `probe`, `watch` | `mark_down` → `set_copy_state("lagging")`; catch-up bails | Unfenced map write; overwrites `in_sync` that P2 just wrote |
| `sweep` | `set_copy_position` is lease-fenced → 0 rows | Harmless |
| `place` | `add_joining_copy`, `remove_copy_row` (unfenced), `remove_database` (destructive) | Races P2 on `joining` rows and can drop a live database under P2 |

```mermaid
sequenceDiagram
    participant P1 as P1 serve
    participant PG as repl_lease
    participant P2 as P2 serve
    P2->>PG: claim writer:ws → fence 8
    P1->>PG: renew → no row → stopped = true
    Note over P1: Recommended: Layout tasks exit; serve drops the layout
    loop every 3 s (standby)
        P1->>PG: open_writer_with → None (P2 holds it)
    end
    Note over P2: P2 dies; lease expires after 10 s
    P1->>PG: open_writer_with → fence 9
    Note over P1: P1 is the writer again; claim_job resumes
```

**Options.**

- **Exit `Layout` background tasks on `is_stopped()`, expose `Layout::is_stopped()`, and have `serve` drop stopped layouts and retry claim every renew interval (recommended).** Closes C3's safety hole (backed by the SQL fencing of the same fix against TOCTOU) and makes two-process HA symmetric: a standby that lost or never held a lease actually takes over when the active holder dies, matching [README.md](./README.md#running-venus-graph-serve). Re-claims should run per workspace so a graph quorum wait ([H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)) cannot block other wikis or `claim_job`.
- **Only exit `Layout` tasks on `is_stopped()`, with no reconcile loop in `serve`.** Smaller change inside `surrealastic` and fully fixes C3's safety half, but leaves the workspace permanently unwritable on that process until restart (one-shot failover in HA).

**What each option touches.** o1 (taken): restores R3, R55, R82, R83; strengthens R45, R56. o2: restores R3, R55 but amends R83 (the workspace stays unwritable until restart).

**Taken (2026-12-06).** Exit every `Layout` background task when `writer.is_stopped()` is true, expose `Layout::is_stopped()`, and have `serve` drop stopped layouts and re-run `open_writer_with` per workspace on a backoff of at least `renew`. The task exit and the SQL lease fencing (C3) can land first; the `serve` reconcile second. scale.md's Roles already require it. Closed: exiting tasks only and keeping the dead layout until restart.

**Impact.** Adds one failed `claim_lease` per unheld workspace every 3 s (same class as renew, never on the per-write or per-read path). Lease semantics, fences, router, and monitor do not change; Option B is a strict subset of Option A so task-exit + SQL fencing can land first and `serve` reconcile second.

**Auto-take verdict:** auto-takeable — o1 restores R3, R55, R82, R83 and strengthens R45, R56; no interface change; compatible with D11, D12. Evidence: R3, R45, R55, R56, R82, R83; E14. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D11. Where does the graph quorum wait happen on restart?

**In one sentence.** `venus-graph serve` must not block read routing, failure monitoring, or healthy workspaces behind one wiki's graph quorum wait — and ideally a layout opens with the graph set gated on writes while search shards and probes stay live.

**Surrounding context & data flow.** Today `project::serve` opens every workspace layout serially before starting `Monitor` and `Router`. Inside `Layout::open`, `Cluster::claim` → `Writer::load_set` → `Writer::fence_read_set` loops forever whenever 1 of 3 graph nodes answers (because `any_answer == true` disables the `config.down` escape hatch). As a result, losing 2 graph nodes before a `serve` restart kills reads from the surviving graph copy, kills all search queries, stops the monitor lease for the whole cluster, and blocks every other wiki in `VENUS_GRAPH_WORKSPACES`.

```mermaid
flowchart LR
    S["serve startup"] -->|"Today"| A["open(ws1) blocks on quorum →<br/>ws2, Monitor, Router never start"]
    S -->|"Recommended"| B["1. Start Monitor & Router<br/>2. Open layouts concurrently<br/>3. Unresolved quorum gates writes only"]
```

**Options.**

- **Start `Monitor` and `Router` first AND gate writes on an unfinished quorum inside `Writer` (recommended).** Matches [scale.md — writer takeover](../scale.md#writer-takeover) ("that set's writes wait; reads continue") even across a single-process restart, keeps search shards/probes/placement alive for the affected wiki, and isolates workspaces from one another.
- **Keep `Layout::open` blocking on quorum; only reorder `serve` to start `Monitor`/`Router` first and spawn layout opens in background tasks.** Smaller change in `surrealastic` and preserves the existing `quorum_wait` test contract where `open_writer_with` itself blocks until quorum returns, but leaves that wiki's shard probes, queue pump, and placement dormant until 2 graph nodes answer.

**What each option touches.** o1 (taken): restores R16, R20, R22, R58, R75. o2: amends R22 at level 1 (`Layout::open` keeps blocking).

**Taken (2026-12-06).** `serve` starts `Monitor` and `Router` first and opens workspaces concurrently, and a set whose majority does not answer within `REPL_DOWN_MS` finishes its claim with writes gated (`quorum_pending`: no head chosen and no lsn issued until the majority read and fence complete), exactly as scale.md's Writer takeover step 2 and failure detection already say. The `graph_copies.rs` `quorum_wait` test asserts that the first write waits while reads succeed. Closed: keeping `Layout::open` blocking and only reordering start-up.

**Impact.** No change to safety or fencing: no graph lsn is ever issued before a majority is fenced and read. If Option 1 is chosen, `graph_copies.rs`'s `quorum_wait` test updates to assert that the first *write* waits (while reads succeed) instead of asserting that `open_writer_with` hangs.

**Auto-take verdict:** auto-takeable — o1 restores R16, R20, R22, R58, R75 (writes wait, reads continue, the claim returns); o2 would amend R22 at level 1. Evidence: R16, R20, R22, R58, R75. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D12. Should draining remove a copy when no spare zone exists to preserve `set.copies`?

**In one sentence.** Draining a node must not silently drop a replica set below its configured `copies` when no spare zone can host a replacement.

**Surrounding context & data flow.** `homes(set_id, set.copies, &members)` filters out `draining` and `removed` nodes. When an operator drains a node in a cluster with no spare zone (for example, draining 2 of 3 search nodes with `copies = 2`, or draining 1 of 3 graph nodes with `copies = 3`), `homes` returns fewer than `set.copies` nodes. Today `place_set` computes `ready` only over that shrunk `wanted` list (`wanted.iter().filter(|n| !replaced(n)).all(in_sync)`), which is already `true` on the remaining copies — so `place_set` deletes the draining copy immediately with no successor.

```mermaid
flowchart LR
    D["drain_node(N) when spare zones = 0"] --> H["homes() returns k < set.copies"]
    H -->|"Today: ready checks only<br/>the k remaining copies → true"| R1["Draining copy deleted;<br/>set runs permanently at k < copies<br/>(can drop graph below ack)"]
    H -->|"Recommended: require<br/>in_sync count >= set.copies"| R2["Draining copy kept + warning;<br/>operator adds node or uses remove_node"]
```

**Options.**

- **Block copy removal on a `draining` node if removing it would drop the set below `set.copies` `in_sync` copies, and log a warning (recommended).** Honors [plan.md step 12](./plan.md#12-step-third-node) ("Do not: Remove a copy before its successor is `in_sync`"), prevents accidental double-drain outages, and still lets an operator force-remove a dead node via `remove_node`.
- **Allow draining down to `ack` copies (status quo allows down to 1 copy regardless of `ack`).** Lets an operator drain a node in a constrained cluster without adding a replacement first, at the cost of silently losing redundancy (or halting `ack > 1` graph writes if two nodes are drained).

**What each option touches.** o1 (taken): strengthens R44, R45, R73; adds a successor condition to R78 and R85. o2: touches no rule; a silent loss of redundancy.

**Taken (2026-12-06).** `place_set` removes a copy on a `draining` node only when `wanted` still holds at least `set.copies` non-replaced `in_sync` copies (a real successor exists); otherwise it keeps the copy and logs one warning per set, and the node stays `draining`. `remove_node` remains the operator's force path. The README's taking-a-node-out note says so. Closed: removing the copy anyway as long as `ack` copies remain `in_sync`.

**Impact.** Normal drains with a spare zone (like step 12's 3-node search cluster draining 1 node) behave identically. Constrained drains fail safe instead of shrinking the replica set.

**Auto-take verdict:** auto-takeable — o1 strengthens R44, R45, R73 and adds a successor condition to R78 (level 3) and R85 (readme), neither of which contradicted a level-1 rule; compatible with D14. Amendments: the README clause and the plan step 12 bullet (landed). Evidence: R44, R45, R73, R78. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D13. How should a `joining` copy at `applied_lsn = 0` be filled?

**In one sentence.** An empty `joining` copy (`applied_lsn = 0`) should initialize via `/export` + `/import` snapshot plus tail catch-up once the source is more than one batch ahead, instead of replaying up to a million historical log rows one transaction at a time.

**Surrounding context & data flow.** Both step 12 (search node join and delayed replacement) and step 13 (1-to-3 graph scale-up) call `Layout::place_set` → `add_joining_copy` → `writer.start_catch_up` with `rebuild: false`. Inside `LaneCopy::catch_up`, a snapshot is triggered *only* when the source's `_repl_log` range read returns empty (i.e. lsn 1 was already trimmed). Because search sets retain up to `REPL_LOG_RETAIN = 1M` entries (24 h) and graph sets are never trimmed before step 14, almost every join and replacement replays the full history transaction by transaction over WebSocket — rewriting superseded versions of every doc repeatedly and blocking on a single lane.

```mermaid
flowchart LR
    J["New joining copy (applied = 0,<br/>head = 500 000, log untrimmed)"] -->|"Today: rebuild = false"| R1["Replays 500 000 txns sequentially<br/>(never snapshots while lsn 1 exists)"]
    J -->|"Recommended: to > REPL_CATCHUP_BATCH"| R2["GET /export + POST /import at L0<br/>then replay only L0+1..=head"]
```

**Options.**

- **Snapshot whenever `applied == 0` and `to > REPL_CATCHUP_BATCH` (or always for `joining` when `to > 0`), replay below that (recommended).** Matches [plan.md step 12](./plan.md#12-step-third-node) and [scale.md — replacement and join](../scale.md#replacement-and-join) ("filled by snapshot from an in-sync copy plus catch-up"), respects `REPL_MAX_BUILDS_PER_NODE`, and fixes [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish) with the same change.
- **Keep replay-until-trimmed and update the docs.** Avoids snapshot temp-file and build-slot overhead on small/medium logs, but makes joining and replacement O(history) on active wikis.

**What each option touches.** o1 (taken): restores R13, R47, R49, R79, R80, R84 but amends R48 and R50 at level 1. o2: the mirror image.

**Taken (2026-12-13).** An empty copy (`applied_lsn = 0`) snapshots when the source is more than `REPL_CATCHUP_BATCH` ahead, then replays only `L0 + 1` through the head, even while `_repl_log:1` is retained. A `joining` copy snapshots whenever the source is past 0. An empty copy that is not `joining`, and whose source is at most one batch ahead, replays from 1. A copy already past 0 still replays while the log holds the rows it needs, and snapshots only when that row was trimmed. scale.md's snapshot section, replacement and join, and restore table say so, as do recover.md steps 1 and 2, plan step 13, and the README. Closed: replaying the whole log for as long as lsn 1 is retained.

**Impact.** One change in `LaneCopy::catch_up` closes the step 12 and step 13 cases ([H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)). Fresh or small wikis (`head <= REPL_CATCHUP_BATCH`) that are not `joining` still take the fast replay path without an HTTP export.

**Auto-take verdict:** needs-human (C1) — o1 restores R13, R47, R49, R79, R80, R84 but amends R48 and R50 at level 1: the design says both things about when an empty copy snapshots, and o2 is the mirror image. A person chooses which line changes. Taken by hand on 2026-12-13. Evidence: R13, R47, R48, R50. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D14. When does `ack` move from 1 to 2 as copies join?

**In one sentence.** Raising a wiki from 1 graph copy to 3 should keep `ack = 1` until a second copy is actually `in_sync`, instead of raising `ack` to 2 immediately and stalling every write while the new copies populate.

**Surrounding context & data flow.** `set_graph_copies(ws, 3)` runs one `UPDATE repl_set SET copies = 3, ack = 2`. On the next placement pass, `Layout::place_set` calls `writer.refresh_policy(&set)` *before* the new copies finish filling. Because graph logs are untrimmed (and `start_catch_up` replays from lsn 1 instead of snapshotting — see [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)), only node 0 is `in_sync` while nodes 4 and 5 spend minutes replaying history. The very next write commits on node 0, enters `settle_short` waiting for a 2nd ack, occupies its lsn, and blocks all further writes until a join finishes.

```mermaid
sequenceDiagram
    participant Op as set_graph_copies(3)
    participant W as Writer / place_set
    participant G0 as :28730 (in_sync)
    participant G4 as :28734 (joining)
    Note over Op,G4: Today: copies=3, ack=2 set at once → writes stall until G4 finishes
    Note over Op,G4: Recommended:
    Op->>W: copies = 3 (ack stays 1)
    W->>G4: snapshot + catch-up (live writes still ack on G0)
    G4-->>W: in_sync (now 2 in_sync copies)
    W->>W: promote repl_set.ack = 2 (majority active)
```

**Options.**

- **Two-step policy promotion: raise `copies` to 3 first, then promote `ack` to 2 automatically once ≥ 2 copies are `in_sync` (recommended).** Zero write downtime during a live 1-to-3 scale-up, and pairs cleanly with snapshotting empty `joining` copies.
- **Raise `copies` and `ack` together (today).** One SQL statement, and every live graph write blocks for the full duration of the first copy's join (and risks [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference) if restarted mid-join).

**What each option touches.** o1 (taken): adds the promotion rule; R5, R6, R54 unchanged; amends R77, a Done description. o2: keeps R77; every write stalls for the join ([H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)).

**Taken (2026-12-06).** `set_graph_copies` raises `copies` first; `place_set` promotes `repl_set.ack` to the majority atomically once that many copies are `in_sync`. During the window durability is 1-of-1, as before the scale-up, and with D15 taken the joining copies are not counted toward the read set. The README and plan step 13 say that `ack` follows the copies. Closed: raising `copies` and `ack` together.

**Amended (2026-12-21, D17).** A copy counts toward that promotion only when it is `in_sync` above lsn 0 and holds a `_repl:state` row. A catch-up that returns at head 0 leaves the copy `joining`.

**Impact.** During the join window durability remains 1-of-1 (same as before the scale-up started); the moment a second copy reaches `in_sync`, `ack = 2` engages without operator intervention.

**Auto-take verdict:** auto-takeable — o1 adds the promotion rule with R5, R6, R54 unchanged and amends only R77, a level-3 Done description (a dated bullet); compatible with D15, which it relies on, and with both options of D13. Amendments: the README and plan step 13 sentences (landed). Evidence: R5, R6, R54, R77. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D15. Which copies count toward a takeover quorum when `ack > 1`?

**In one sentence.** A majority takeover on a 3-copy graph set must only count copies that have actually joined and hold a `_repl:state` row — never empty `joining` copies or wiped disks — unless every configured copy answers empty.

**Surrounding context & data flow.** For `ack = 2` on `copies = 3`, takeover durability rests on quorum intersection: any read of `copies − ack + 1 = 2` copies overlaps any acknowledged write pair. That math only holds if every copy in the read set was a candidate member of the write quorum. Today, `read_one` converts a missing database or missing `_repl:state` row into `CopyRead::Empty(Seen { applied: 0, applied_fence: 0, row: false })`, and `fence_read_set` inserts it straight into `confirmed`. `reference_of` filters out `lagging`, `refused`, and `failed`, but not `joining` or `row: false`; `promote_at_head` then flips those empty copies to `in_sync`.

```mermaid
flowchart LR
    PG["repl_copy:<br/>G0 in_sync (lsn 500)<br/>G4 joining (empty)<br/>G5 joining (empty)"] --> F["fence_read_set<br/>needs 2 answers"]
    F -->|"Today: G4 & G5 confirm<br/>as Empty (0,0)"| R1["reference = (0,0)<br/>G4 & G5 → in_sync<br/>Next write = lsn 1<br/>G0 wiped as divergent"]
    F -->|"Recommended: ignore joining<br/>and Empty while any copy has row"| R2["Waits for G0 (row: true)<br/>G0 kept as truth<br/>G4 & G5 filled from G0"]
```

This happens in two real cases: (1) a restart mid-scale-up from 1 to 3 copies while node 0 misses the 400 ms `PROBE_DIAL` or is `down`; (2) two graph volumes wiped while the one surviving volume is briefly slow or `down`.

**Options.**

- **Non-`joining` copies with a `_repl:state` row, falling back to empty only when all `copies` answer empty (recommended).** Closes both the mid-join restart hazard and the double-wipe + slow-survivor hazard. A brand-new wiki or a deliberate all-copies-wiped rebuild still opens cleanly at lsn 0 because every copy answers `Empty`.
- **Any non-`joining` copy (exclude `joining` only).** Fixes the 1-to-3 scale-up case with a smaller diff, but two wiped disks plus one slow survivor can still outvote and erase the survivor.

**What each option touches.** o1 (taken): strengthens R16, R18, R24, R74. o2: strengthens R16 and R18 partly; the double-wipe case stays ([C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)).

**Taken (2026-12-06).** A majority read set on an `ack > 1` set counts only non-`joining` copies that hold a `_repl:state` row; an `Empty` (`row: false`) copy counts only when every configured non-`joining` copy answered empty (a brand-new set or an all-copies-wiped rebuild). `reference_of` never elects a `joining` copy and prefers `row: true`. scale.md's Writer takeover step 2 states it. Closed: excluding `joining` copies only.

**Amended (2026-12-21, D17).** The same distinction holds on an `ack` 1 set: a state read that timed out is not an answered-empty read, and the claim does not conclude a restart while a live member's read is outstanding.

**Impact.** If two of three graph disks are permanently lost at once, takeover now waits for the third copy (or operator restore from step 14 backup) instead of silently restarting from 0. Normal takeovers with ≥ 2 populated copies are unchanged.

**Auto-take verdict:** auto-takeable — o1 strengthens R16, R18, R24, R74: the overlap argument holds only for copies that were ack candidates. Evidence: R16, R18, R20, R24, R74. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D16. How does `lost` tell `serve` which docs to re-project?

**In one sentence.** When a divergent graph copy is discarded, `lost` needs to hand `venus-graph serve` the actual affected `doc_id`s from `_layout_commit` so `graph_jobs.dirty_doc_ids` re-projects them, rather than passing only the workspace UUID.

**Surrounding context & data flow.** Under `run_job` (`jobs.rs`), every commit is tagged with `job.workspace_id`. When `report_lost` reads the discarded tail on a divergent copy, it hands `[workspace_id]` to `GraphOwner::lost`, which calls `requeue(pool, ws)`. If `graph_jobs` has no row left (the common case after a flush completed), `requeue` inserts `wiki_sha = '', dirty_doc_ids = '{}'`; if a newer row exists, it keeps only the newer flush's `dirty_doc_ids`. Either way, `main.rs`'s claim loop deletes the empty row via `record_sha`, and once extraction lands, `dirty_doc_ids` will not contain the docs from the lost commit. Meanwhile, `_layout_commit:{lsn}` on the divergent copy already stores every item's opaque `item` string (= `doc_id` in Venus) for every commit in the discarded tail.

```mermaid
flowchart LR
    DC["Divergent graph copy<br/>_repl_log & _layout_commit<br/>(lsn > common)"] -->|"Today: tags = [ws_uuid]"| Q1["requeue: dirty_doc_ids = '{}'<br/>lost docs never re-projected"]
    DC -->|"Recommended: tags + item ids<br/>from _layout_commit:{common+1}.."| Q2["requeue: merge item ids into<br/>graph_jobs.dirty_doc_ids"]
```

**Options.**

- **Read affected `item` ids from `_layout_commit:{common+1}..` on the divergent copy (or pass them into `lost`) and merge them into `graph_jobs.dirty_doc_ids` (recommended).** Keeps `surrealastic` free of Venus types (`item` is already an opaque string in `_layout_commit`), keeps `Entry.tag` small on bulk commits, and aligns with [scale.md — divergence](../scale.md#divergence) ("re-derive from the current source").
- **Encode job and doc ids into `Entry.tag`.** Avoids changing the `Owner::lost` signature, but bloats `tag` on bulk jobs (up to 256 docs per commit) and still requires `requeue` to parse `tag` and merge into `dirty_doc_ids`.

**What each option touches.** o1 (taken): adds an optional `items` parameter to the hook (R2, R25, R72, R76, additive); strengthens R26. o2: keeps the hook; tags bloat on bulk jobs.

**Taken (2026-12-06).** Before a divergent commit-set copy is dropped, the writer reads the item ids of its tail from `_layout_commit:{common+1}..` (paged, beside the log tags) and passes them to `lost` (`Owner::lost` gains the item ids; `item` stays an opaque string in surrealastic). `requeue` merges them, deduplicated, into `graph_jobs.dirty_doc_ids` and keeps a non-empty `wiki_sha`; `serve` never deletes a re-queued row that names docs without projecting them. scale.md's Divergence says `lost` receives tags and item ids. Closed: encoding doc ids into `Entry.tag`.

**Impact.** Affects only the commit-set divergence path (`report_lost` → `GraphOwner::lost` → `requeue`). No per-write overhead.

**Auto-take verdict:** auto-takeable — o1 adds an optional `items` parameter to the hook (R2, R25, R72, R76: additive, C2) and strengthens R26; the documented semantics of `lost` are unchanged. The weakest of the set: a hook signature change. Amendments: divergence.md step 4 and plan step 13 (landed). Evidence: R2, R25, R26, R72, R76. Matrices: `.review-work/scale-audit/05-decisions.md` (option notes, decision × rule, decision × decision); rule register: `.review-work/scale-audit/01-rules.md`.

---

### D17. What a claim does when the only data-holding copy's state read is missed while empty `joining` copies answer

**In one sentence.** On an `ack` 1 set whose only data-holding copy misses its state read, the two empty `joining` copies must not become the members that restart the set and raise `ack`.

**Surrounding context & data flow.** D14 keeps `ack` at 1 until two copies are `in_sync`. D15's majority rule applies when `ack > 1`. On the `ack` 1 window, `fence_read_set` counts every answer, and a read that exceeds `PROBE_DIAL` is a miss. Two misses make the claim treat that copy as unreachable. The empty `joining` copies then answer, the claim concludes `restarted` at head 0, their catch-up returns at once, and `promote_ack` raises `ack` on them. A later write leaves the silent copy out. The finding is [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies). The refindings file records this decision as R-D1.

**Options.**

- **Both halves (taken).** An empty copy is not a member until a fill gave it rows, and a claim does not conclude `restarted` while a live member's read timed out. The first half makes the damage impossible. The second makes the wrong election rarer under load.
- **An empty copy is not a member until a fill gave it rows.** A catch-up that returns at head 0 leaves the copy `joining`. `promote_ack` and `admit_unseen` count only copies `in_sync` above lsn 0 that hold a `_repl:state` row. A genuinely fresh set stays `joining` until its first write, and an all-empty claim's restart stays valid for a set with no history.
- **A claim does not conclude `restarted` while a live member's read timed out.** The missed read is told from an answered-empty one. A data node that is really down waits for the quorum instead of restarting, which is the case D8 exists for.

**What each option touches.** Option 3 (taken): amends D14 and D15 at the `ack` 1 window; D8's restart stays once the node is down for `REPL_DOWN_MS` and every remaining answer is empty. Option 1 alone leaves the wrong election possible under load. Option 2 alone leaves an empty copy able to count as `in_sync` at 0.

**Taken (2026-12-21).** Both halves. A catch-up that returns at `applied 0` with the head still 0 leaves the copy `joining`. `promote_ack` and `admit_unseen` count only a copy that is `in_sync` above lsn 0 and holds a `_repl:state` row. In `fence_read_set`, a read that timed out is not an answered-empty read, so the claim does not elect head 0 from empty `joining` answers while a live member's read is outstanding. Once that node has been down for `REPL_DOWN_MS` and every remaining answer is empty, the restart stays the D8 case. scale.md's replica-set rule, writer takeover, and Do-not lines say so, as do recover.md step 5 and plan step 13. The code change is [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies), the task that covers R-D1. Closed: either half alone.

**Impact.** The `ack` 1 join window can no longer restart a set that still has history on a silent copy. A fresh all-empty set still restarts. L13's `fence_read_set` back-off lands after H20, and the back-off does not turn a timed-out read into an empty answer.

**Verdict:** taken by hand (2026-12-21), option 3. Evidence: H18's kept regression test and L20's later-write probe, recorded in the refindings file.

---

### D18. Should a node answer "database does not exist", or should the router's read script check the database itself?

**In one sentence.** A read of a database that was just dropped must fail over. The engine says `The database '…' does not exist` only in strict mode; without it the read answers `[]`.

**Surrounding context & data flow.** M14 classifies that sentence as a link failure. The compose nodes start without `--strict`, so in the default mode `USE` does not check the database and an unguarded read answers `[]`. The delayed drop covers the map-reload window in default mode; the classification itself is live only under `--strict`. The finding is [M33](#m33-the-compose-nodes-run-without-strict-mode-and-a-read-of-a-dropped-database-answers-empty). The refindings file records this decision as R-D2.

**Options.**

- **`--strict` on the six SurrealDB compose services and in the deployment's unit (taken).** The engine answers the sentence M14 already classifies. A `USE` of a missing namespace or database is an error everywhere, so the `-init` services and a copy's build create the database before any statement names it.
- **A `_repl:state`-exists check at the head of the router's read script.** A copy without the row answers `behind` and fails over, in either mode. One guard more per read.

**What each option touches.** Option 1 (taken): adds the strict-mode rule to the read path and to compose. Option 2: adds a router guard and leaves the nodes in default mode.

**Taken (2026-12-21).** `--strict` on the six SurrealDB compose services and in the deployment's unit. scale.md's read path, plan step 2, and the README say so. The compose change is M33. Closed: the router guard.

**Impact.** A read of a dropped database fails over. Builds and `-init` services must create the database before a statement names it.

**Verdict:** taken by hand (2026-12-21), option 1. Evidence: M14's probe, recorded in the refindings file.

---

### D19. The dev shape's seeding rule, and a warning for `copies = 2`

**In one sentence.** The dev shape keeps L4's literal seeding rule, and the operator procedure is to join the first graph node before the first `serve` start.

**Surrounding context & data flow.** L4 seeds the dev nodes only under `VENUS_GRAPH_DEV_SHAPE`, when `repl_node` is empty, or when pool `graph` holds no node but the dev shape's. A deployment that joins only search nodes first still gets node 0 seeded, because pool `graph` is then empty of a real node. The finding is [L27](#l27-the-dev-shapes-seeding-rule-and-copies--2). The refindings file records this decision as R-D3. The even-`copies` warning was a separate choice: L4's Flow names `copies = 2`, and its bullets do not.

**Options.**

- **Keep the literal rule and document the procedure (taken).** The shape seeds into an empty `repl_node`, or into a map whose pool `graph` holds no node but the dev shape's. "Join the first graph node before the first `serve` start" is in scale.md's replacement-and-join step.
- **The stricter rule.** No non-dev node in any pool. A deployment that joined search nodes first gets a graph pool with no node, and its first graph node must be joined before any set can be placed.

**What each option touches.** Option 1 (taken): documents the rule L4 already implements. Option 2: changes `dev_shape`. The even-`copies` warning is not part of option 1.

**Taken (2026-12-21).** Keep the literal rule and document the procedure. The even-`copies` warning stays as L4's Fix left it. scale.md's replacement-and-join step, plan.md's shape, and the README say when the shape seeds and that the first graph node is joined first. Closed: the stricter rule.

**Impact.** No code change. A deployment that joins only search nodes first still gets node 0 seeded.

**Verdict:** taken by hand (2026-12-21), option 1. Evidence: L4's record, in the refindings file.

---

### D20. When a shard waits in `rebuild_waiting`, what health does the set report?

**In one sentence.** A shard whose queue rebuild cannot finish makes the set yellow, with the reason, the same way a parked commit does; health returns when the rebuild lands.

**Surrounding context & data flow.** `rebuild_queue` at open, and `rebuild_waiting_shard` on the pump, record a shard whose queue could not be rebuilt. The shard answers `behind`. `store::pool_health` reads `in_sync` copies on `up` nodes and the parked reason. It does not read `rebuild_waiting`. The health table says Yellow when some sets have fewer than `copies`, or a shard holds a parked commit. A waiting rebuild is the same kind of degraded-but-acking state: writes to the commit set can still ack, and word search lacks that shard until the rebuild lands.

**What each option touches.** o1 (taken): adds to R86 and R58, the same addition D6 made for a parked commit; amends nothing at level 1. o2: contradicts R58 (red is a set that cannot ack) — dropped. o3: leaves R86 unrestated for this wait.

**Taken (2026-12-23, auto).** Yellow, with the reason. The probe reports the wait the way it reports a parked shard, and the reason clears when the rebuild lands. Closed: red, and leaving the wait in the log.

**Impact.** Health gains a reason the probe must clear. A waiting shard no longer looks green or merely short of copies.

**Auto-take verdict:** auto-takeable — o1 adds to R86 the way D6 added a parked commit; no interface, ownership, or model change; compatible with D6. Evidence: R58, R86; static read of `pool_health`, `parked_health`, `rebuild_waiting`. Matrices: `.review-work/scale-audit/05-decisions.md`.

---

### D21. What bounds a send or a read on an already-open socket?

**In one sentence.** A send and a maintenance read on a socket that is already open use the 8 s bound a lane send and a dial already use.

**Surrounding context & data flow.** L8 bounded the dial at 8 s, the same bound `LaneCopy::send` uses after the gate. The SDK's `query_timeout` does not reach the WebSocket engine. `run_body`, a catch-up's `state_of`, and `log_sizes` still wait without a bound on an open socket. Other bounds already in the code are `PROBE_DIAL` (400 ms) and `IO_TIMEOUT` (120 s, the HTTP path). Reusing 8 s adds no knob.

**What each option touches.** o1 (taken): restores the timeout model L8 and the write path already state; adds the same bound to the maintenance reads and to `run_body`; no new knob. o2: contradicts L8's recorded reason for 8 s — dropped. o3: leaves a paused node holding the job.

**Taken (2026-12-23, auto).** 8 s. Closed: 400 ms, and 120 s.

**Impact.** A paused node on an open socket fails the send or the read at 8 s, as a dial already does. A slow but live node can hit the bound and be treated as a miss, as a send already can.

**Auto-take verdict:** auto-takeable — o1 reuses the 8 s bound already chosen for this socket class; no new operator concept; compatible with D4 and L8. Evidence: L8's record; static read of `run_body`, `state_of`, `log_sizes`, `LaneCopy::send`. Matrices: `.review-work/scale-audit/05-decisions.md`.

---

## Issues

Ordered by severity. Role: the pass that found it (`Architect`, `Security`, `Performance`, `Cross-role`), or the kind of defect. The last line of each issue names the earlier file and id it comes from, or the ones it merges.

| # | Severity | Issue | Role / Kind | When | Decision | Status |
| --- | --- | --- | --- | --- | --- | --- |
| [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there) | Critical | A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there | Architect / Correctness | Live (lost reply + other targets failing) | D1 taken, D2 taken | 🟢 Done |
| [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference) | Critical | Empty or `joining` copies count as the takeover quorum, and a silent survivor of a wiped majority is rebuilt from an empty reference | Architect / Data loss | Live (a restart mid-scale-up while joining copies are empty; two graph copies wiped while the survivor is slow or down) | D15 taken, D8 taken | 🟢 Done |
| [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease) | Critical | A fenced writer's layout keeps acting: placement and probe write copy state and membership, and drop databases, without the lease | Cross-role / Authority | Live (the window after a lease moves; E14) | D10 taken | 🟢 Done |
| [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) | High | Engine, I/O, and statement errors are classified by substring: engine errors count as body rejections and link words eject nodes | Security / Classification | Live (E1, E9); Latent (hole on overlapping writes) | — | 🟢 Done |
| [H2](#h2-one-oversized-document-wedges-a-wikis-writes) | High | One oversized document wedges a wiki's writes | Robustness | Live | — | 🟢 Done |
| [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) | High | A malformed stored body is replayed as empty, skipped, or fails every refill, depending on the table | Security / Unmarshalling | Latent (corrupt or Display-mangled row) | D2 taken | 🟢 Done |
| [H4](#h4-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies) | High | `verify_rows` splices table names a peer returns into SQL sent to other copies | Security / Injection | Latent (compromised or buggy copy) | — | 🟢 Done |
| [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist) | High | A body read from a peer is replayed under the writer's fence with only the denylist | Security / Poisoning | Latent (compromised source copy) | D2 taken | 🟢 Done |
| [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | High | A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever | Security / Validation | Latent (corrupt or hostile copy) | D5 taken | 🟢 Done |
| [H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal) | High | The health probe rejects hostnames and TLS URLs and needs an IP literal | Cross-role / Deployment | Latent (blocks TLS and multi-host) | — | 🟢 Done |
| [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | High | A job larger than one entry strands its committed chunks off every shard | Architect / Correctness | Live (multi-chunk job, later chunk fails) | D3 taken | 🟢 Done |
| [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything) | High | `serve` never reclaims a writer lease, opens layouts before the router and monitor, and one wiki's quorum wait blocks everything | Architect / Availability | Live | D10 taken, D11 taken | 🟢 Done |
| [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads) | High | One gated socket per node serialises every wiki's writes and reads | Performance / Concurrency | Live | D4 taken | 🟢 Done |
| [H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands) | High | Retention scans and trims under a 400 ms cap inline on the write path, so a trim of more than a few thousand rows never lands | Cross-role / Scale | Live (a trim range past a few thousand entries) | — | 🟡 In progress |
| [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point) | High | Whole-log reads on the claim and rebuild paths: `report_lost`, `log_fences(1..=tip)`, and `divergence_point` | Cross-role / Scale | Live on any graph with a history; Latent past ~64 MiB | — | 🟢 Done |
| [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) | High | Catch-up reads a whole batch of bodies by count through the live socket, and a slice over 64 MiB resets the connection | Security / Scale | Live (gate hold); Latent (slice over 64 MiB) | D4 taken | 🟢 Done |
| [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | High | The graph set stores every item body four times per commit, and neither `_repl_log` nor `_layout_commit` is ever trimmed | Architect / Scale | Live | D7, D9 taken | 🟢 Done |
| [H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item) | High | Commit chunking is quadratic in items and statements: past 256 items about 16 ms per item | Performance / CPU | Live (seconds on a few hundred real documents) | — | 🟢 Done |
| [H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops) | High | `NOTIFY repl_map` storms Postgres: every position write and 0-row update notifies, `place_all` runs per notice and stalls on serial drops | Performance / Load | Live (amplified with multiple workspaces and shards) | — | 🟢 Done |
| [H17](#h17-draining-below-copies-zones-silently-shrinks-redundancy) | High | Draining below `copies` zones silently shrinks redundancy | Architect / Placement | Live | D12 taken | 🟢 Done |
| [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish) | High | New and replacement copies join by full log replay instead of snapshot, and `ack` rises before they finish | Architect / Scale | Live (any untrimmed log; a live 1-to-3 scale-up) | D13, D14 taken | 🟢 Done |
| [H19](#h19-a-divergent-reply-before-ack-rebuilds-inline-on-the-write-path) | High | A `divergent` reply before ack rebuilds inline on the write path | Performance / Availability | Live | — | 🟢 Done |
| [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies) | High | A claim that misses the only data-holding copy's read restarts an `ack` 1 set on its empty `joining` copies | Architect / Data loss | Live (a 3-copy set at `ack` 1, two empty `joining` copies, the data copy's state read over `PROBE_DIAL`) | D17 taken (R-D1) | 🔴 Open |
| [M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics) | Medium | Degenerate map rows: `ack = 0` acks a write with nothing committed, `shard_count = 0` panics | Security / Validation | Latent (operator SQL, restored backup) | — | 🟢 Done |
| [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards) | Medium | Operator strings reach SurrealQL as identifiers and HTTP as headers, and `LIKE` patterns as wildcards | Security / hardening | Latent (non-dev) | — | 🟢 Done |
| [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns) | Medium | The body rule is a denylist of four patterns | Security / hardening | Latent | — | 🟢 Done |
| [M4](#m4-rids-are-deleted-with-no-table-allowlist) | Medium | `rids` are deleted with no table allowlist | Security / poisoning | Live (needs a wrong `rids`) | — | 🟢 Done |
| [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) | Medium | Guard replies are recognised by substring in arbitrary server text | Security / Classification | Live, rare (E3) | — | 🟢 Done |
| [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever) | Medium | Bad inputs panic instead of failing the job, and a repeating job error is retried every second forever | Cross-role / Robustness | Live (the retry); Latent (the panic, E13) | — | 🟢 Done |
| [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | Medium | A shard entry every copy refuses blocks that shard's queue forever | Architect / Dead state | Latent (schema-refused shard body) | D6 taken | 🟢 Done |
| [M8](#m8-repairs-have-no-retry-refused_again-is-never-repaired-or-replaced-and-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed) | Medium | Repairs have no retry, `refused_again` is never repaired or replaced, and a rebuild stopped by `node is down` strands the copy `failed` | Architect / Dead state | Live (transient repair failure; the `node is down` follow-up); Latent (second refusal) | — | 🟢 Done |
| [M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder) | Medium | A catch-up refusal never enters the refused repair ladder | Architect / Dead state | Latent (schema drift while a copy was down) | — | 🟢 Done |
| [M10](#m10-rebuild_queue-errors-fail-layoutopen-so-a-slow-search-copy-takes-the-graphs-writer-down) | Medium | `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down | Architect / Availability | Latent (commit copy over 400 ms at open) | — | 🟢 Done |
| [M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies) | Medium | A `graph_jobs` row is stranded when its claimant dies | Architect / Dead state | Live (E7) | — | 🟢 Done |
| [M12](#m12-the-shard-backlog-is-unbounded-in-memory-loaded-whole-at-takeover-and-drained-inline-on-the-write-path) | Medium | The shard backlog is unbounded in memory, loaded whole at takeover, and drained inline on the write path | Performance / Memory | Live after a shard outage; Latent (long outage, large backlog) | — | 🟡 In progress |
| [M13](#m13-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send) | Medium | The guarded-write reply echoes every row, and every entry is validated, serialised, and echoed several times per send | Performance | Live | — | 🟢 Done |
| [M14](#m14-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over) | Medium | Reads after a database switch fail as statement errors instead of failing over | Architect / Availability | Latent (map-reload window) | — | 🟢 Done |
| [M15](#m15-every-write-costs-every-shard-a-transaction-cursor-only-for-shards-without-items) | Medium | Every write costs every shard a transaction, cursor-only for shards without items | Performance / Scale | Latent (many shards) | — | 🔴 Open |
| [M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer) | Medium | The snapshot transport trusts its temp file, a truncated transfer, and an unbounded peer | Scale / Security | Live (temp file); Latent (shared host; truncation; black hole) | — | 🟢 Done |
| [M17](#m17-reader-inputs-have-no-size-limits) | Medium | Reader inputs have no size limits | Security / DoS | Latent (needs a caller) | — | 🟢 Done |
| [M18](#m18-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) | Medium | Every connection signs in as SurrealDB root, and reads are not proved read-only | Security | Live | — | 🟢 Done |
| [M19](#m19-the-http-client-reads-responses-whole-and-has-no-response-size-cap) | Medium | The HTTP client reads responses whole and has no response size cap | Security / OOM | Latent (bad node) | — | 🟢 Done |
| [M20](#m20-unwanted-joining-rows-are-never-garbage-collected) | Medium | Unwanted `joining` rows are never garbage-collected | Architect / Dead state | Live | — | 🟢 Done |
| [M21](#m21-remove_copy_rows-never-the-last-copy-subquery-races-under-read-committed) | Medium | `remove_copy_row`'s "never the last copy" subquery races under `READ COMMITTED` | Architect / Race | Latent (two concurrent removals on one set) | — | 🟢 Done |
| [M22](#m22-lost-cannot-re-run-the-lost-docs-in-production) | Medium | `lost` cannot re-run the lost docs in production | Architect / Correctness | Live (`serve`) | D16 taken | 🟢 Done |
| [M23](#m23-late-divergent-on-a-graph-set-is-dropped-by-settle_late) | Medium | Late `divergent` on a graph set is dropped by `settle_late` | Architect / Correctness | Live | — | 🟢 Done |
| [M24](#m24-common_against-picks-the-first-in_sync-copy-in-map-order-and-can-skip-lost) | Medium | `common_against` picks the first `in_sync` copy in map order and can skip `lost` | Architect / Correctness | Live | — | 🟢 Done |
| [M25](#m25-rederive_head-bypasses-quorum-and-extra-tail-rules) | Medium | `rederive_head` bypasses quorum and extra-tail rules | Architect / Authority | Live (rare) | — | 🟢 Done |
| [M26](#m26-rederive_reachable-still-takes-the-raw-maximum-of-whichever-copies-answer) | Medium | `rederive_reachable` still takes the raw maximum of whichever copies answer | Architect / Authority | Live (rare: a catch-up whose source vanished) | — | 🔴 Open |
| [M27](#m27-a-shard-waiting-in-rebuild_waiting-is-not-a-health-signal) | Medium | A shard waiting in `rebuild_waiting` is not a health signal | Architect / Availability | Live (a queue rebuild that cannot finish) | D20 taken | 🔴 Open |
| [M28](#m28-admit_unseen-never-admits-an-unseen-copy-behind-the-head) | Medium | `admit_unseen` never admits an unseen copy behind the head | Architect / Correctness | Latent (a copy unseen at the claim and behind the head) | — | 🔴 Open |
| [M29](#m29-layoutdrop-leaves-spawned-lanes-detached) | Medium | `Layout::drop` leaves spawned lanes detached | Architect / Availability | Latent (a layout dropped while its lanes run) | — | 🔴 Open |
| [M30](#m30-a-flips-copy-whose-open-time-rebuild-failed-is-in_sync-on-empty-rows) | Medium | A flip's copy whose open-time rebuild failed is `in_sync` on empty rows until the pump's retry | Architect / Correctness | Latent (an epoch flip whose open-time rebuild failed) | — | 🔴 Open |
| [M31](#m31-moverfinish-marks-a-copy-in_sync-before-its-rederive) | Medium | `Mover::finish` marks a copy `in_sync` before its rederive | Architect / Authority | Live (rare) | — | 🔴 Open |
| [M32](#m32-reads-and-writes-on-an-open-socket-to-a-paused-node-are-unbounded) | Medium | Reads and writes on an open socket to a paused node are unbounded | Performance / Async | Latent (a paused node on an already-open socket) | D21 taken | 🔴 Open |
| [M33](#m33-the-compose-nodes-run-without-strict-mode-and-a-read-of-a-dropped-database-answers-empty) | Medium | The compose nodes run without strict mode, and a read of a dropped database answers empty | Architect / Deployment | Live (compose without `--strict`) | D18 taken | 🔴 Open |
| [L1](#l1-default-root-credentials-and-plaintext-transport) | Low | Default root credentials and plaintext transport | Security | Latent (non-dev) | — | 🟢 Done |
| [L2](#l2-numeric-environment-values-wrap-silently-and-configuration-knobs-accept-zero) | Low | Numeric environment values wrap silently, and configuration knobs accept zero | Robustness | Latent (misconfiguration) | — | 🟢 Done |
| [L3](#l3-serve-handles-only-ctrl-c) | Low | `serve` handles only Ctrl-C | Robustness | Live | — | 🟢 Done |
| [L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated) | Low | The dev shape is seeded into every deployment, and `GRAPH_COPIES` is unvalidated | Architect / Deployment | Latent (production node ids differ) | — | 🟢 Done |
| [L5](#l5-node-ids-sort-as-text) | Low | Node ids sort as text | Robustness | Latent (≥ 10 nodes) | — | 🟢 Done |
| [L6](#l6-an-epoch-flip-opens-in_sync-copies-on-empty-databases) | Low | An epoch flip opens `in_sync` copies on empty databases | Robustness | Latent (all graph copies wiped) | — | 🟢 Done |
| [L7](#l7-sql-text-and-node-responses-reach-the-log) | Low | SQL text and node responses reach the log | Security / info | Live | — | 🟢 Done |
| [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner) | Low | Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry and a paused copy hangs the job runner | Performance / Async | Latent (partition) | — | 🟢 Done |
| [L9](#l9-small-hardening-gaps) | Low | Small hardening gaps | Security / Robustness | Latent | — | 🟢 Done |
| [L10](#l10-clusterensure-recreates-the-old-database-name-after-every-switch) | Low | `Cluster::ensure` recreates the old database name after every switch | Architect / Hygiene | Latent (any rebuilt copy) | — | 🟢 Done |
| [L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets) | Low | The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets | Performance | Live | — | 🔴 Open |
| [L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send) | Low | `query_json` makes three copies of every result set; items are cloned about eight times before the first send | Performance | Live | — | 🟢 Done |
| [L13](#l13-small-postgres-sql-and-polling-costs) | Low | Small Postgres, SQL, and polling costs | Performance | Live | D17 taken | 🔴 Open |
| [L14](#l14-a-refill-reads-every-_layout_item-row-with-its-body) | Low | A refill reads every `_layout_item` row with its body | Performance / Scale | Latent (large wiki) | — | 🟢 Done |
| [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design) | Low | Design rules with no code, and `journal.rs` with no design | Architect / Conformance | Live (planned steps) | — | 🔴 Open |
| [L16](#l16-remove_copy-drops-the-lane-while-catch-up-is-in-flight) | Low | `remove_copy` drops the lane while catch-up is in flight | Performance / Async | Live | — | 🟢 Done |
| [L17](#l17-drained_nodes-marks-an-empty-draining-node-removed-on-the-first-tick) | Low | `drained_nodes` marks an empty `draining` node `removed` on the first tick | Robustness | Live | — | 🔴 Open |
| [L18](#l18-nodestateparse-silently-maps-unknown-text-to-down) | Low | `NodeState::parse` silently maps unknown text to `Down` | Robustness | Latent (schema drift or manual DB edit) | — | 🟢 Done |
| [L19](#l19-probe_node-reads-one-arbitrary-database-and-treats-does-not-exist-as-healthy) | Low | `probe_node` reads one arbitrary database and treats "does not exist" as healthy | Robustness | Live | — | 🟢 Done |
| [L20](#l20-test-coverage-gaps-in-compose-third_node-and-graph_copies) | Low | Test coverage gaps in `compose`, `third_node`, and `graph_copies` | Test coverage | Live | — | 🟢 Done |
| [L21](#l21-reallocate_delay-can-start-late-when-listen-repl_map-is-blocked) | Low | `reallocate_delay` can start late when `LISTEN repl_map` is blocked | Robustness | Latent (LISTEN down while `REPL_MAP_RELOAD_MS` is 30 s) | — | 🔴 Open |
| [L22](#l22-implied_element_field-tolerates-in-and-out-for-every-table) | Low | `implied_element_field` tolerates `in` and `out` for every table | Robustness | Latent | — | 🔴 Open |
| [L23](#l23-park_set-and-switch_copy_databases-lock-a-sets-copy-rows-in-no-shared-order) | Low | `park_set` and `switch_copy_databases` lock a set's copy rows in no shared order | Architect / Race | Latent (the sweep against a removal) | — | 🔴 Open |
| [L24](#l24-a-joining-shard-copy-can-serve-the-sets-own-database-name) | Low | A `joining` shard copy can serve the set's own database name | Architect / Correctness | Latent (a machine re-joined without a wipe) | — | 🔴 Open |
| [L25](#l25-serves-exit-expires-writerws-by-name) | Low | `serve`'s exit expires `writer:{ws}` by name | Architect / Authority | Latent (a lease lost in the instant before the stop) | — | 🔴 Open |
| [L26](#l26-a-body-parameter-named-like-a-guard-variable) | Low | A body parameter named like a guard variable | Security / hardening | Latent | — | 🔴 Open |
| [L27](#l27-the-dev-shapes-seeding-rule-and-copies--2) | Low | The dev shape's seeding rule and `copies = 2` | Architect / Deployment | Latent | D19 taken | 🟢 Done |
| [L28](#l28-the-re-queued-docs-projection-is-the-next-boards) | Low | The re-queued docs' projection is the next board's | Architect / Correctness | Latent (the extraction board) | — | 🔴 Open |
| [L29](#l29-project_live-is-red-on-the-base) | Low | `project_live` is red on the base | Test | Live (timing) | — | 🔴 Open |
| [L30](#l30-monitor_live-fails-on-the-base-under-load) | Low | `monitor_live` fails on the base under load | Test | Live (load) | — | 🔴 Open |
| [L31](#l31-layout_live-failed-once-with-key-collision-on-a-fresh-scratch) | Low | `layout_live` failed once with `key collision` on a fresh scratch | Test | Latent (seen once) | — | 🔴 Open |
| [L32](#l32-l20s-new-h17-step-is-flaky) | Low | L20's new H17 step is flaky | Test | Live (one failure in five) | — | 🔴 Open |
| [L33](#l33-venus-graphs-suites-lack-required-features) | Low | venus-graph's suites lack `required-features`; `Router::testing_reset` is public in release builds | Test / hardening | Live (a feature-less `--all-targets` check) | — | 🔴 Open |
| [L34](#l34-the-e2e-harness-leaks-one-anonymous-docker-volume-per-run) | Low | The e2e harness leaks one anonymous Docker volume per run | Harness | Live | — | 🔴 Open |
| [L35](#l35-document-debts-the-fixes-left) | Low | Document debts the fixes left | Document | Live (`recon` red on the documents) | — | 🔴 Open |
| [L36](#l36-docker-exec-at-15-s-a-call-on-this-machine) | Low | `docker exec` at 15 s a call on this machine | Environment | Live on this machine | — | 🟢 Accepted |

## Fix order

**Next (2026-12-23).** Finish **H11** and **M12**, already in progress. The next new unit is **H20**: the R-D1 code change (D17, option 3), the data-loss edge of the `ack` 1 join window. **M33** can start beside it: D18's `--strict` flag shares no files with H20. The rereview of 2026-12-23 moved M27–M32, L24, L26, and L28 onto the related waves below; each is eligible (D20 and D21 taken, the others need no decision).

The order below is the reviewer's, by risk and dependency. It is the tie-break between fixes that are ready together. Waves 1–8 are finished except the two units still in hand in wave 6. Waves 9–15 hold every remaining issue.

1. **C1 with H3.** The only finding that silently diverges copies on an honest path, and the swallowed parse error that advances a copy whose data change never happened. Taken D1: no head rollback over a sent lsn; resend the same body until ack. Taken D2: a digest on the log row. Abort the apply task on timeout. Fail on an unparseable or malformed stored body. H3 🟢 **Done on 2026-12-07** (commit `2690ead2`); C1 🟢 **Done on 2026-12-09** (commit `6c8e83f1`).
2. **C2 with D15 and D8 taken, then C3 with D10 taken.** Data loss on a restart mid-scale-up or a double wipe with one slow node (fix before enabling `GRAPH_COPIES=3` anywhere), and a dead writer's unfenced copy-state, membership, and database-drop writes. Count only copies that hold a state row toward a quorum, quarantine the survivor, exit the layout's tasks when the writer stops, and fence every map write on the lease. C2 🟢 **Done on 2026-12-11** (commit `045826ad`). C3 🟢 **Done on 2026-12-12** (commit `7c06bd14`).
3. **H1**, then **H2** and **M6.** Reply and error classification by variant feeds the refused, hole, and rebuild decisions everywhere else; it is local and makes the next fixes observable. Then the two ways one bad document takes a wiki's writes or its job loop down: the oversized-document wedge, and the panic / endless retry in `run_job`. M6 🟢 **Done on 2026-12-08** (commit `d47b1e74`). H1 🟢 **Done on 2026-12-12** (commit `70f461e2`). H2 🟢 **Done on 2026-12-12** (commit `b27a6bb4`).
4. **H4**, **H5**, **H6**, **M1**, **M2**, **M3**, **M4**, **L26**. Trust boundaries at the peer and the Postgres row edge: the identifier allowlist in `verify_rows`, reserved tables off limits to replayed bodies, a fence ceiling (D5 taken), policy row validation, identifier and header validation, the body allowlist, the `rids` allowlist. L26 requires a body parameter of the form `p<n>` in `accept_sql`, the stronger form of M13's send-time refusal. M1 🟢 **Done on 2026-12-12** (commit `b753269d`). H5 🟢 **Done on 2026-12-12** (commit `37ede256`). H6 🟢 **Done on 2026-12-12** (commit `7bedbad2`). H4 🟢 **Done on 2026-12-12** (commit `c9793a41`). M3 🟢 **Done on 2026-12-13** (commit `f4d7c5f7`). M4 🟢 **Done on 2026-12-13** (commit `9bece147`). M2 🟢 **Done on 2026-12-14** (commit `870c7659`). L26 🔴 **Open**.
5. **H8**, **M7**, **M8**, **M9**, **M10**, **H9**, **H18**, **H17**, **H19**, **M20**, **M21**, **M22**, **M23**, **M24**, **M25**, **M11**, **M5**. Dead states and availability on the layout and the writer. Taken D3: fan out each chunk as it commits, and split at document boundaries. Then the dead-letter for refused shard entries (D6 taken), repair retry and the post-switch `lagging` state, the catch-up refusal ladder, best-effort `rebuild_queue`, the lease reclaim and start-up order in `serve` (D10, D11 taken), snapshot joins and `ack` promotion (D13 and D14 taken), safe draining (D12 taken), the rebuild off the write path, garbage-collected `joining` rows, the locked copy removal, what `lost` receives (D16 taken), late and mis-sourced divergence handling, `rederive_head`'s read set, the stranded `graph_jobs` row, and the guard marker. M11 🟢 **Done on 2026-12-08** (commit `2936bf06`). M5 🟢 **Done on 2026-12-12** (commit `5d0b459a`). H19 🟢 **Done on 2026-12-12** (commit `ec782d1c`). H17 🟢 **Done on 2026-12-13** (commit `12aff4b3`). H8 🟢 **Done on 2026-12-13** (commit `00ee118b`). H9 🟢 **Done on 2026-12-14** (commit `9631c04b`). M7 🟢 **Done on 2026-12-14** (commit `eca90388`). M8 🟢 **Done on 2026-12-14** (commit `ecd8f1fa`). M9 🟢 **Done on 2026-12-15** (commit `759932ea`). M10 🟢 **Done on 2026-12-15** (commit `ec557f12`). M20 🟢 **Done on 2026-12-15** (commit `d9fb9476`). M24 🟢 **Done on 2026-12-18** (commit `ecd66448`). H18 🟢 **Done on 2026-12-18** (commit `93001702`). M23 🟢 **Done on 2026-12-19** (commit `ba15f009`). M22 🟢 **Done on 2026-12-20** (commit `40ef9826`). M25 🟢 **Done on 2026-12-20** (commit `627a5567`). M21 🟢 **Done on 2026-12-20** (commit `b282f4f6`).
6. **H11**, **H12**, **H13**, **H14**, **M12**. The log is the one resource the design leaves unbounded until step 14: a trim that lands, paged claim, rebuild, and `report_lost` reads, a byte bound on catch-up slices, the graph set's storage (D9 and D7 taken), and a bounded backlog. H12 🟢 **Done on 2026-12-12** (commit `3af0aff3`). H13 🟢 **Done on 2026-12-14** (commit `f7d44d66`). H14 🟢 **Done on 2026-12-14** (commit `2f90c8b5`). M12 🟡 **In progress** since 2026-12-21. H11 🟡 **In progress** since 2026-12-21.
7. **H10**, **M13**, **H16**, **H15**. Throughput. Taken D4: a per-node pool, live entries alone on the gated socket, maintenance on its own sockets. Then the reply echo and the per-send work, the `NOTIFY repl_map` storm and placement off the notice loop, and incremental chunk sizing. H16 🟢 **Done on 2026-12-12** (commit `a1d504e5`). H10 🟢 **Done on 2026-12-12** (commit `6f1a9079`). H15 🟢 **Done on 2026-12-12** (commit `3425060d`). M13 🟢 **Done on 2026-12-20** (commit `e736a7da`).
8. **H7**, **M16**, **M17**, **M18**, **M19**, **L1**, **L4**. Before any non-loopback deployment: the probe, the snapshot transport, reader caps, least privilege, the HTTP client, the credentials, the seeded dev shape. M17 🟢 **Done on 2026-12-11** (commit `5cb86d89`). H7 🟢 **Done on 2026-12-12** (commit `e6272590`). M19 🟢 **Done on 2026-12-13** (commit `99fa8268`). M18 🟢 **Done on 2026-12-19** (commit `9a0c4bdf`). L1 🟢 **Done on 2026-12-19** (commit `d290379d`). L4 🟢 **Done on 2026-12-20** (commit `47b50377`). M16 🟢 **Done on 2026-12-21** (commit `960fcb31`).
9. **M14**, **M15**, **M27**, **M29**, **M30**, **M32**, **L2**, **L3**, **L5**–**L22**. Correctness windows, polling costs, logging, and test coverage. L5 🟢 **Done on 2026-12-12** (commit `e271eab2`). L10 🟢 **Done on 2026-12-12** (commit `fa14c583`). L2 🟢 **Done on 2026-12-13** (commit `9c1c9058`). L7 🟢 **Done on 2026-12-13** (commit `2c8c9dde`). L18 🟢 **Done on 2026-12-13** (commit `5157d16f`). L14 🟢 **Done on 2026-12-18** (commit `83913215`). L9 🟢 **Done on 2026-12-19** (commit `ec7ba599`). L16 🟢 **Done on 2026-12-19** (commit `714f3026`). L19 🟢 **Done on 2026-12-19** (commit `092cdc93`). L6 🟢 **Done on 2026-12-19** (commit `051ccccb`). L3 🟢 **Done on 2026-12-20** (commit `d082a9de`). L12 🟢 **Done on 2026-12-20** (commit `564d91b7`). M14 🟢 **Done on 2026-12-21** (commit `bc61e826`). L8 🟢 **Done on 2026-12-21** (commit `c82e087f`). L20 🟢 **Done on 2026-12-21** (commit `03aac58f`). Still open from this wave: **L11** 🔴 after H11; **L13** 🔴 (D17 taken; its `fence_read_set` bullet follows H20, and the other nine bullets wait for M12); **L15** 🔴 (plan steps 14–15, and the `journal.rs` gate); **L17**, **L21**, **L22** 🔴 (documentation, last wave). **M15** stays parked for plan step 15. Moved here by the rereview of 2026-12-23: **M27** 🔴 (D20 taken: a waiting rebuild is yellow, with M7's parked health); **M29** 🔴 (the drop ends the writer lanes, with C3 and H9); **M30** 🔴 (a failed replay is not `in_sync`, with L6); **M32** 🔴 (D21 taken: 8 s on an open socket, with L8).
10. **H20**, **M28**, **L24**, then **M33**. H20 is the task that covers R-D1 (D17, option 3): both halves, before L13's `fence_read_set` back-off. H20 🔴 **Open**. M28 admits an unseen copy that answers behind the head, on the same path that admits one at the head. M28 🔴 **Open**. L24 fills a `joining` copy by snapshot when the source is past 0, so it does not serve the set's own name on a machine re-joined without a wipe. L24 🔴 **Open**. M33 is the compose flag D18 took, and the deployment unit states the same flag. M33 🔴 **Open**. These are the next units after H11 and M12.
11. **M26**, **M31**, **L23**, **L25**. The remaining findings whose fix has one shape and needs no further choice: `rederive_reachable` under M25's quorum rule, `finish` rederiving before it marks a copy `in_sync`, the shared `node_id`-ordered pre-lock in `park_set` and `switch_copy_databases`, and a `Layout` lease release that checks this writer's fence. M26 🔴 **Open**. M31 🔴 **Open**. L23 🔴 **Open**. L25 🔴 **Open**.
12. **L11**, then **L13**. L11 follows H11: the row verify moves off the probe task once retention has its own budget. L13's nine other bullets follow M12, because both touch the layout's drain and probe costs; its `fence_read_set` bullet follows H20, and that back-off does not turn a timed-out read into an empty answer. L11 🔴 **Open**. L13 🔴 **Open**.
13. **L32**, **L33**, **L34**, **L29**, **L30**, **L31**. Test and harness hygiene. L32 hardens L20's H17 wait. L33 sets `required-features` and keeps `testing_reset` behind `fault`. L34 removes the throwaway Postgres with its volume. L29 attributes `project_live`'s two phases before a product change. L30 bounds `monitor_live` on the probe's own outcome. L31 stays open until the `key collision` on a fresh scratch recurs. L32 🔴 **Open**. L33 🔴 **Open**. L34 🔴 **Open**. L29 🔴 **Open**. L30 🔴 **Open**. L31 🔴 **Open**.
14. The rereview of 2026-12-23 closed this wave. M27, M29, M30, and M32 moved to wave 9. M28 and L24 moved to wave 10. M31 moved to wave 11. L26 moved to wave 4. L28 moved to wave 15.
15. **L17**, **L21**, **L22**, **L15**, **L28**, **L35**. The last wave: documentation, after every code unit. L17 records that `drain_node` on an empty node becomes `removed` on the next monitor tick. L21 records that `REPL_MAP_RELOAD_MS` bounds fallback detection when `LISTEN` is down. L22 records the import assumption for relation fields `in` and `out`. L15 marks the planned rules, gates `journal.rs`, and records the recover.md step 6 choice. L28 records what a re-queue leaves until the extraction board projects the docs. L35 writes the document debts `recon` still fails on. L17 🔴 **Open**. L21 🔴 **Open**. L22 🔴 **Open**. L15 🔴 **Open**. L28 🔴 **Open**. L35 🔴 **Open**.

**Parked.** M15, deferred to plan step 15 by its own fix.

L27 🟢 **Done on 2026-12-21** (docs; D19 kept the seeding rule, and the procedure is written).

**Accepted.** L36 🟢 **Accepted**: the machine's Docker daemon, not the repository.

---

## C1. A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there

**Severity:** Critical. **Role:** Architect. **When:** Live. **Status:** 🟢 Done (2026-12-09, commit `6c8e83f1` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack) ("That lsn stays the head and stays occupied by that body"), [scale.md — guarded write](../scale.md#guarded-write) (`already`). Code: `Writer::write` (the `rollback_head` branch), `Mover::settle_short`, `LaneCopy::send`, `LaneCopy::catch_up` (`applied >= job.to` returns `Ok`), `Mover::finish` (`applied = max(reached, to)`), `guard::script` (`already` compares `(lsn, fence)` only).

**Actual (2026-12-09, commit `6c8e83f1`).** `Writer::write` (D1): a transport miss on a sent lane is an unknown outcome — the nobody-committed branch sorts `Rejected` (every copy refused the body: the head may move back), `NotSent` (no send reached a copy: the head moves back) and `Unknown` (a send left the socket unanswered: the lsn stays occupied and `settle_short` resends the same body until `ack` copies hold it); on a shard set the unknown outcome hands the settle to a task and returns `Err` at once, so the pump keeps the commit queued, and the occupied gate (`SetRt.occupied`, lsn → the body's digest) refuses the pump's re-send of that same body at once. `LaneCopy::send`: a `sent` flag raised when the request is handed to the socket; the 8 s timeout aborts the apply task and classifies the miss as not reached or unknown by that flag. `Mover::finish` and `LaneCopy::catch_up`: a copy found above `to` is recorded where it is, never raised to `to`, and the head is rederived (`rederive_head_boxed`). D2: `_repl_log.digest` — `Body::digest`, xxh3-64 of the statements and parameters with object keys sorted — stored by the writer (`link::ensure`'s DDL gains the field; `apply_past_the_gate` binds it), compared by the guard's `already` branch (`divergent` on a mismatch; a row with `NONE` or `` — written before this release — is not compared) which now raises `_repl:state.fence`; a catch-up ensures the target's log schema before it reads its reference. Tests added: `venus-graph/tests/graph_copies.rs` `resent_until_ack`, `refused_body_with_lost_replies`; `surrealastic/tests/recover.rs` `a_second_body_at_the_same_lsn_is_divergent`, `a_copy_found_above_the_head_moves_the_head`; `surrealastic/tests/layout.rs` and `src/writer.rs` `an_unknown_outcome_is_resent_not_rolled_back`; `src/writer.rs` `finish_does_not_promote_a_copy_above_to`, `a_timed_out_apply_is_aborted`; `src/guard.rs` `already_compares_the_digest_of_the_logged_body`; `src/body.rs` `the_digest_is_one_bodys_whatever_the_key_order`. Before the change: `graph_copies` failed at graph_copies.rs:250 (the second body dropped as `already`); the two recover tests panicked at recover.rs:2845 and :2908. After: on the branch the four suites whole — `layout_live` 57, `recover` 91, `live` 13, `graph_copies` 1 — and unit 73 + 24 + 6 + 73 + 4; on the base after the merge the regression tests 2 + 1, `layout_live` 57 (128 s) and `graph_copies` 1 passed. Two stalls, both resolved (`.review-work/scale-audit/07-fixes/99-integration.md`): the first full `layout_live` run on this tree hung on seven queue tests — the shard write awaited its settle and held the pump — fixed by the shard path above; the second hung on `a_gone_reference_abandons_the_tip`, a race the new `ensure` in `catch_up` widened — fixed by moving it ahead of the reference read. The pump's re-send after an unknown outcome lands one duplicate, idempotent shard entry at the next lsn (recorded, not measured); a read on a socket whose server stops answering still has no timeout (H10, H13, L8).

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

## C2. Empty or `joining` copies count as the takeover quorum, and a silent survivor of a wiped majority is rebuilt from an empty reference

**Severity:** Critical. **Role:** Architect. **Kind:** Data loss. **When:** Live (a restart or lease move while `GRAPH_COPIES=3` joining copies are still empty and node 0 is slow or `down`; two graph volumes wiped while the survivor is briefly slow or `down`); Latent for the silent-survivor variant (two of three graph copies wiped while the third is paused or `down` at the claim). **Status:** 🟢 Done (2026-12-11, commit `045826ad` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) steps 2 and 4 ("any majority overlaps any acknowledged pair"), [scale.md — replacement and join](../scale.md#replacement-and-join) ("a `joining` copy is filled by snapshot from an in-sync copy"), [Restore, case by case](../scale.md#restore-case-by-case) (covers "every copy" and "one copy" only). Code: `Writer::fence_read_set`, `read_one`, `reference_of`, `Writer::promote_at_head`, `Writer::load_set` (`restarted`), `Mover::note_out` → `common_against` → `fail_at` → `Mover::rebuild` → `LaneCopy::snapshot` → `report_lost` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Layout::open` (`flip_epoch`), `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `GraphOwner::lost` in [project.rs](../../../../crates/venus-graph/src/project.rs).

**Actual (2026-12-11, commit `045826ad`).** `Writer::fence_read_set` (D15): a `joining` copy is read but counts for nothing — `quorum_member` (configured, not `joining`, not on a `removed` node) and `quorum_reached` (at least `majority` row-holding members, or every member answered empty) form the `ack > 1` majority over the set's members; two empty copies are not "an answer" either, so two wiped copies plus a silent survivor neither return as the read set nor end the claim early, and after `down` the existing all-unseen escape opens the set. `reference_of` never elects a `joining` copy and ranks by `(row, applied, applied_fence)`; `promote_at_head` skips `joining` copies; `load_set` leaves them out of `unseen`. Survivor (D8): a configured copy outside the read set of a `restarted` claim, or an unseen copy that did not answer when an all-unseen claim's first write finds every answering copy empty, with `repl_copy.applied_lsn > 0`, is recorded; the moment it answers with data it is `failed`/`survivor` (`FailReason::Survivor`, the `repl_copy_reason_check` constraint) — never a write target, a catch-up source, the head a rederive adopts, or a rebuild target; `lost` is not called for it; the writer logs the export command. The guard sits in the catch-up job and in `finish`/`rederive_head`/`rederive_reachable` as well as in `note_out`/`rebuild`: `divergence_point` treats a survivor ahead of a wiped source as not divergent, and C1's `finish` rederived the head from it before that. Tests added: `writer.rs` `an_empty_copy_counts_only_when_every_member_is_empty` (before: `two empty copies formed the quorum`), `read_set_is_a_quorum_and_skips_a_lagging_reference` extended (before: `two joining copies outvoted the copy that holds the history`); `venus-graph/tests/graph_copies.rs` `joining_copies_do_not_form_the_quorum` (case 1; before, on the base sources: `Joining: the takeover formed its quorum from the joining copies`, then `commit set restarted; shards move to epoch 2`) and `a_silent_survivor_is_quarantined` (case 2, E17; before: `Survivor: :28735 is in_sync/None, holds 6 log rows (kept 5), lost 2 jobs; the majority wrote 1 then 6`). `no_lost_ack` keeps its assertions with a new choreography: its old takeover (one row, one wiped copy, one stopped copy) now waits for the stopped copy, by the ruling on D15. Scenario (b) drives the all-unseen escape rather than the sketch's "resume, write once": under D15 a 3-copy `ack 2` claim with two wiped copies never completes on the survivor alone; the operator's path is to lower `copies`, then scale up. Commit `045826ad` (the merge of `56a46230`). After the merge: unit 74 + 24 + 6 + 10; `graph_copies` 1 (65 s) and `recover` 91 (128 s) passed whole on the base. `project` not run — it hangs on the base since C1's merge (`project_live`), see `99-integration.md`. Found, not changed: the all-unseen escape restarts a commit set at lsn 1 without the H7 epoch flip or `owner.rebuild`, so nothing re-runs the jobs (pre-existing, the M3 escape path); `applied_lsn > 0` lags the position sweep by up to a second; `cluster.rs::mark_failed` (a test hook) does not know `survivor`; `ack 1` sets are outside D15.

**Affects.** The acked graph history, including model edges that are not in git and have no backup before step 14. Shards keep their cursors at the old head, so new commits starting at 1 are skipped as behind the cursor.

**Flow. Case 1: empty `joining` copies outvote the populated copy (a restart mid-scale-up).**

1. A wiki starts with 1 graph copy on node 0 at lsn 500. `set_graph_copies(ws, 3)` sets `copies = 3, ack = 2`.
2. Placement (`Layout::place_set`) inserts `joining` rows for nodes 4 and 5 in `repl_copy`, before their databases are created or filled.
3. `serve` restarts (or the writer lease moves) while nodes 4 and 5 are still empty and node 0 is `down` or misses `PROBE_DIAL` (400 ms).
4. `fence_read_set` computes `majority = read_set_need(2, 3) = 2`. `read_one` sees no database on nodes 4 and 5 and returns `CopyRead::Empty(Seen { applied: 0, applied_fence: 0, row: false, pg_state: "joining" })`.
5. `fence_read_set` inserts both into `confirmed`. `confirmed.len() >= 2` is true, so the claim returns without node 0.
6. `reference_of` filters out `lagging`, `refused`, and `failed`; it does **not** filter out `joining` or `row: false`. It elects node 4 at `(0, 0)` as the reference.
7. `promote_at_head` marks nodes 4 and 5 `in_sync` in memory and Postgres. Because `ack > 1` and `read` is non-empty, `load_set` leaves `unseen` empty. Pool health becomes **green** on two empty databases.
8. The next write issues lsn 1 under the new fence and acks on nodes 4 and 5.
9. Node 0 returns, receives an entry expecting `prev = 1` (or catches up), and hits `divergent`. `Mover::note_out` computes `common = 0`, rebuilds node 0 **from an empty copy**, calls `report_lost` for the entire history, and `drop_database` deletes node 0's database containing all 500 acked commits.

```mermaid
sequenceDiagram
    participant W as New writer
    participant G0 as :28730 (in_sync, lsn 500, slow/down)
    participant G4 as :28734 (joining, empty)
    participant G5 as :28735 (joining, empty)
    W->>G4: _repl:state
    G4-->>W: Empty (0, 0)
    W->>G5: _repl:state
    G5-->>W: Empty (0, 0)
    Note over W: confirmed = 2 >= majority (2)
    Note over W: reference = G4 (0, 0), G4 & G5 promoted in_sync
    W->>G4: write lsn 1 → ok
    W->>G5: write lsn 1 → ok (acked)
    Note over G0: returns → divergent → rebuilt from G4 → 500 acked commits dropped
```

**Flow. Case 2: a wiped majority and a silent survivor.**

1. Copies A and B are wiped; C's node is `down` or paused. A new writer claims.
2. `load_set`: the read set is A and B (a majority for `ack` 2), both read "no row" → `restarted`, head 0, `owner.rebuild` (a no-op until step 14); `Layout::open` flips the shards to a new epoch. On an `ack > 1` set a copy outside the read set is not tracked as unseen.
3. C resumes. The first entry (lsn 1, prev 0) is sent to C too; C answers `divergent` (it holds 1..=1000 of the old history).
4. `note_out` → `common_against` (common point 0) → `fail_at(C, Divergent)` → `rebuild(C)` from A at L0 0: `report_lost` reads C's whole log and `lost` re-queues every job; the export of the empty A is imported into C's second database; the switch removes C's old database.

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

The quorum is honoured in both cases, but the entries the surviving copy holds were acked when the other two copies were alive (scale.md: "A graph write that was acknowledged survives the loss of any one copy"); losing two copies is outside that promise, yet the data is still there and the layer is the thing that deletes it. scale.md's restore table covers "every copy" and "one copy", not "a majority wiped or still empty, the last copy silent or slow".

**Fix.** Follows [D15](#d15-which-copies-count-toward-a-takeover-quorum-when-ack--1) and [D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority), both taken.

1. Exclude `joining` copies (in `repl_copy.state`) from `live` in `fence_read_set`, from `reference_of`, and from `promote_at_head`. A `joining` copy has never been part of an ack quorum ([D15](#d15-which-copies-count-toward-a-takeover-quorum-when-ack--1)).
2. In `fence_read_set`, a `CopyRead::Empty` (`row: false`) copy does not count toward `majority` when `ack > 1` unless **every** configured non-`joining` copy of the set answered `Empty` (the genuine brand-new set or all-copies-wiped rebuild case).
3. In `reference_of`, never elect a `joining` copy; prefer any copy with `row: true` over `row: false`.
4. For a claim that was nevertheless `restarted` with a configured copy outside the read set: in `load_set`, record every such copy whose `repl_copy.applied_lsn` is above 0 as a survivor; `note_out`/`rebuild` refuse to rebuild such a copy, mark it `failed` with reason `survivor`, and log the export command ([D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority)). Add `survivor` to `FailReason` and the `repl_copy_reason_check`; placement treats it like `version` (left alone).
5. Record both cases in scale.md's restore table, and state in [Writer takeover](../scale.md#writer-takeover) step 2 that the majority read set is formed from non-`joining` copies that hold `_repl:state` (or all configured copies when every copy is empty).
6. **Test:** live on `graph` with `GRAPH_COPIES=3` (`graph_copies.rs` harness): (a) a takeover while nodes 4 and 5 are empty/`joining` and node 0 is slow/`down` keeps node 0 as the reference and fills 4 and 5 from it; (b) three graph copies, two wiped, the third paused at the claim: write five jobs, wipe G0 and G4, pause G5, take over; resume G5, write once; assert G5 still holds `_repl_log` 1..=5, its row is `failed`/`survivor`, `lost_jobs()` is empty, and the writer logged the export hint. Sketch kept as E17.

**Trade-offs.** If two of three graph volumes are permanently wiped and lost at once, the claim now waits for the surviving third copy (or an operator restore) instead of silently restarting from 0: the safe behaviour for a majority-acked durable store. For the survivor, the set stays on two fresh copies until an operator acts; a survivor row is never recycled automatically.

**Decisions:** [D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) taken, [D15](#d15-which-copies-count-toward-a-takeover-quorum-when-ack--1) taken.

**Merges:** scale-audit-v2 C1; graph-copies-review C1.

---

## C3. A fenced writer's layout keeps acting: placement and probe write copy state and membership, and drop databases, without the lease

**Severity:** Critical. **Role:** Cross-role. **Kind:** Authority. **When:** Live (the window between a lease moving and the old writer's next renew tick — a GC pause, a partition to Postgres but not to SurrealDB; two `serve` processes; any writer that receives a real `fenced` reply or `StoredFence`). **Status:** 🟢 Done (2026-12-12, commit `7c06bd14` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — roles](../scale.md#roles) ("Writer: Never writes without the lease"), [scale.md — failure detection](../scale.md#failure-detection) ("Copy state is written by that wiki's writer"), [scale.md — replacement and join](../scale.md#replacement-and-join). Code: `Layout::open` (`place`, `probe`, `sweep`, `pump`, `watch` tasks), `Layout::place_set`, `Layout::probe_set`, `remove_database` / `built_databases` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Writer::mark_lagging`, `promote_at_head`, `finish`, `fail_at`, `force_lagging` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::set_copy_state`, `store::fail_copy`, `store::add_joining_copy`, `store::remove_copy_row` (plain, unfenced `INSERT`/`UPDATE`/`DELETE`, unlike `set_copy_position`, `set_node_state` and `switch_copy_databases`) in [store.rs](../../../../crates/surrealastic/src/store.rs); `main` in [main.rs](../../../../crates/venus-graph/src/main.rs).

**Actual (2026-12-12, commit `7c06bd14`).** `store.rs`: `lock_lease` (`SELECT 1 FROM repl_lease … WHERE name, holder, fence match AND lease_until > now() FOR SHARE OF l`) fences `add_joining_copy`, `remove_copy_row`, `set_copy_position`, `fail_copy` and `set_copy_state`; a statement that matches 0 rows because the lease moved returns `Ok(false)` (a `fault`-only `fail_copy_unfenced` keeps the `Cluster::mark_failed` test hook working — `cluster.rs`, one line). `writer.rs`: `Mover` carries the lease name; `(lease, holder, fence)` are threaded into `mark_lagging`, `fail_at` and every `set_copy_state`/`fail_copy` call; `Writer::stopped_flag`. `layout.rs`: `Layout::is_stopped()`; every background task (`pump`, `probe`, `sweep`, `place`, `watch`) exits when the writer is stopped, and `probe_set`/`place_set` return early; `place_set` stops placement when a fenced statement returns 0 rows; the placement `REMOVE DATABASE` drops run off the placement loop in a task that holds `cluster.copy_build`, is bounded by `PROBE_DIAL`, re-checks `!stopped` right before the drop, and drops only the base database or one built under `built_fence <= fence` (which is also H16's fix 5). `project.rs`/`main.rs`: `Served::reconcile_layouts` drops stopped layouts and retries `open_writer_with` per workspace on a `renew` backoff, one attempt per workspace at a time, on each tick of `serve`'s loop. Tests added: `tests/recover.rs` `fenced_writer_force_lagging_leaves_copy_in_sync` (E14; before: `left: "lagging"`, `right: "in_sync"`); `venus-graph/tests/third_node.rs` `serve_reconcile_reclaims_expired_lease_and_projects` (two `serve`s on one workspace; A dropped and its lease expired; B's reconcile holds the lease within 15 s and `project` on B's layout commits). Commit `7c06bd14` (the merge of `d35dbd5c`, rebased over H1: both units appended a test to `recover.rs`, both kept). After the merge: unit 75 + 24 + 6 + 10; the regression test and the `third_node` suite (2) on the base; on the branch `layout_live` 57 (193 s) and `third_node` 2 passed whole. The `serve` reconcile is proven at the `serve` + `reconcile_layouts` + `project` layer, not with two OS processes; `project` not run (hangs on the base). No stalls.

**Affects.** `repl_copy.state` and membership as the new writer and the router read them; the live database of a copy the new writer serves; pool health.

**Flow.**

1. Process P1 holds `writer:{ws}` and runs `Layout` with five background tasks (`pump`, `probe`, `sweep`, `place`, `watch`). P1 stalls past its 10 s lease (or receives `fenced`); process P2 claims `writer:{ws}` with `fence + 1` and promotes copies to `in_sync` in Postgres. P1's `spawn_renew` sees `Ok(None)` and sets `writer.stopped = true`.
2. Every *data* path checks `stopped`, so writes stop. `Layout` has its own `stop` flag set only in `Drop for Layout`, and `venus-graph serve` stores `served.layouts` for the lifetime of the process and never checks `writer.is_stopped()` (zero callers outside tests). The layout's pump, probe, sweep, placement, and watch tasks keep running.
3. **Unfenced `lagging` writes (no race needed).** P1's `probe_set` keeps calling `mark_down` → `force_lagging` → `store::set_copy_state(..., "lagging")` against Postgres for any node its own probe cannot reach, overwriting the `in_sync` P2 just wrote. The new writer's memory says `in_sync`, so it never rewrites the row; the router excludes the copy until a writer restart. E14: after the lease moved, the old writer's `force_lagging` set the row to `lagging`.
4. **Membership writes.** P1's `place` task keeps waking on `place_kick` (from `watch_nodes`) and on the probe timer while any node is `down`. `place_set` runs against Postgres with no lease check: it calls `store::add_joining_copy`, inserting `joining` rows and spawning lanes on P1's stopped writer (P1's `start_catch_up` fails at the first batch with `writer stopped`), while the `INSERT` fires `NOTIFY repl_map`, waking P2's placement to race on the same copy.
5. **Destructive removal.** If P1 decided a copy is unwanted before stalling, or computes a stale `wanted` set from a snapshot taken before a node came back or a copy reached `in_sync`, P1 calls `store::remove_copy_row` and `remove_database`: it deletes a `repl_copy` row and runs `REMOVE DATABASE IF EXISTS` on a database P2 is actively serving. If P2 has already re-added a `joining` copy on that node (under the set's base database name), P1's `REMOVE DATABASE IF EXISTS` deletes P2's newly created database.
6. **TOCTOU after an `is_stopped()` check.** Even once `place_set` checks `writer.is_stopped()`, P1's thread can pause right before calling `add_joining_copy` or `remove_copy_row`, lose its lease to P2, and then resume and execute the SQL. `switch_copy_databases` and `set_copy_position` already guard their writes with the `repl_lease (name, holder, fence, lease_until > now())` predicate; `add_joining_copy`, `remove_copy_row`, `set_copy_state`, and `fail_copy` execute bare statements.
7. **Database removal skips the copy build lock.** `place_set` removes the `repl_copy` row, calls `writer.remove_copy`, then runs `remove_database` and `built_databases` → `remove_database` directly against the node: neither acquires `cluster.copy_build(set_id, node)` nor verifies that the lease is still held at `self.writer.fence()`. In-process, if a snapshot or `refill_one` was mid-build on that copy, `built_databases` drops the second database out from under the running import.

```mermaid
sequenceDiagram
    participant P1 as Old serve P1 (stopped, fence 5)
    participant PG as Postgres (repl_copy)
    participant P2 as New serve P2 (active, fence 6)
    participant N3 as :28733
    Note over P2: P2 takes writer:{ws} (fence 6); P1 sets writer.stopped = true
    Note over P1: Layout tasks keep running (stop is only set on Drop)
    PG-->>P1: NOTIFY repl_map
    P1->>PG: add_joining_copy / remove_copy_row (unfenced!)
    P1->>N3: REMOVE DATABASE IF EXISTS (unfenced!)
    P1->>PG: set_copy_state("lagging") from probe_set
    Note over P2,N3: P2's active copy is marked lagging or dropped under it
```

**Fix.** Follows [D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true), taken.

1. Check `inner.writer.is_stopped()` at the top of every `Layout` background loop (`place`, `probe`, `pump`, `sweep`, `watch`) and exit the task immediately when `true`. Also return early in `place_set` and `probe_set` if `self.writer.is_stopped()`.
2. Add the `repl_lease` predicate (`holder`, `fence`, `lease_until > now()`) to `set_copy_state`, `fail_copy`, `add_joining_copy`, `remove_copy_row` and `set_copy_position`, threading `(lease, holder, fence)` from the writer — the same `FOR SHARE OF l` check `store::switch_copy_databases` uses. If the fenced statement affects 0 rows because the lease moved, treat it as a fence loss and stop placement.
3. Hold `cluster.copy_build(set_id, node)` around the database drop for that copy. Only drop databases built under fences `<= self.writer.fence()` (reusing `built_fence`), with the lease still held (`remove_copy_row` succeeded under the lease fence) and `!writer.is_stopped()` right before `REMOVE DATABASE`. Bound the dial/drop with `PROBE_DIAL`, or run it off the placement loop ([H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops)).
4. In `venus-graph serve`, detect stopped layouts (expose `Layout::is_stopped()`), drop them, and periodically attempt to re-claim leases ([D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true), [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)).
5. **Test:** E14 as a regression: after the lease moves, `force_lagging` from the old writer leaves `repl_copy.state` at `in_sync`. Live (`layout_live` or `third_node`): a stopped writer's placement is a no-op — `add_joining_copy` and `remove_copy_row` under a moved lease affect 0 rows, and no `REMOVE DATABASE` reaches the node.

**Trade-offs.** One `repl_lease` primary-key lookup per state or membership transition (never on the per-write or per-read path). A stale writer's in-memory state no longer reaches Postgres, which is the intent.

**Decision:** [D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true) taken.

**Merges:** scale-audit-v2 M3; third-node-issues C1, M1, M2.

---

## H1. Engine, I/O, and statement errors are classified by substring: engine errors count as body rejections and link words eject nodes

**Severity:** High. **Role:** Security. **When:** Live (the misclassification: E1, E9); Latent for the hole consequence (overlapping writes on one set plus a socket reset). **Status:** 🟢 Done (2026-12-12, commit `70f461e2` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [Occupied lsn](./recover.md#3-occupied-lsn) ("A copy refused the body when its transaction failed with anything other than a guard reply, a transport error, or a resource error") and [Hole](./recover.md#4-hole) ("the hole is used only when every copy **rejected** the body"). Code: `SendError::from_query`, `transient_message`, `resource_message`, `query_json`, `query_json_last` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Writer::write` (`every_copy_rejected`, `queue_hole`), `Mover::on_body_error`, `repair` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `fail_kind`, `is_link` in [router.rs](../../../../crates/surrealastic/src/router.rs). The guard's own words are a sibling issue, [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text).

**Actual (2026-12-12, commit `70f461e2`).** `link.rs`: `SendError::from_db` classifies the `surrealdb::error::Db` variant before any text — `Io`, `Ds`, `Tx`, `TxFailure`, `QueryBeyondMemoryThreshold`, `TxRetryable`, `QueryTimedout`, `QueryCancelled` are `Resource` (resent, the copy `lagging`), `Thrown`, `FieldCheck`, `FieldReadonly` are `Body`; the text fallback gains `i/o error`, `memory threshold`, `read-and-deletion-only`, `datastore`; `is_engine_or_io_text` names the texts a hole must never be cut for; `query_json_last` and `query_json_with` no longer put `query {sql}` in the error context (part of L7). `writer.rs`: `Writer::write` cuts a hole only when the refusals are explicit body rejections; an engine- or I/O-shaped refusal takes `rederive_head` instead. `router.rs`: `QueryErr` and `fail_kind_error` classify a read's failure on the `SendError` variant (`Transport`/`Resource` → link, `Body` → behind or statement) — `fail_kind`/`is_link` no longer read the query text; `spawn_query`, `read_set`, `finish_err`, `stop_read` and `Flight::watch` carry it. Tests added: `link.rs` `engine_and_io_errors_are_resource_not_body` (before: `Db::Io(ConnectionReset) must be Resource` — five of six engine texts read as `Body`, E1); `tests/live.rs` `thrown_link_words_do_not_eject_node` (E9: `THROW "connection closed"` in a statement returned verbatim, the node stays eligible; before: `Err("timeout")`, then `Err("behind")`); `tests/recover.rs` `stopped_copy_during_inflight_write_is_lagging_not_hole` (`ack` 1, two copies, `RejectBodyAlways` on B, A stopped while entry N is in flight and N+1 issued: no `_repl_log` row tagged `hole` at N, A ends `lagging`). Commit `70f461e2` (the merge of `c06c0f75`). After the merge: unit 75 + 24 + 6 + 10; the two live tests re-run on the base (`live` 14 and `recover` 92 passed whole on the branch). `Db::DbReadAndDeleteOnly` is not a variant of `surrealdb 2.7.0`: read-and-deletion-only mode is recognised by its text. No stalls.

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

**Severity:** High. **Kind:** Robustness. **When:** Live. **Status:** 🟢 Done (2026-12-12, commit `b27a6bb4` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-12, commit `b27a6bb4`).** `layout.rs`: `ITEM_BYTES_FRACTION = 4` — `max_item_bytes` (`REPL_ENTRY_BYTES / 4`, 1 MiB by default) and `Layout::item_byte_len`; `commit_chunks` refuses a non-delete item over the cap with `item too large: <n> bytes exceeds per-item cap of <cap> bytes` before any lsn is issued. `writer.rs`: `MAX_UNCOMMITTED_RESENDS = 3` — `Mover::settle_short` fails a write after 3 resend rounds in which no copy committed (`lsn {lsn} did not commit after 3 resend rounds`: about 24 s in the settle, 32 s with the first send), rolls the head back when the entry is the tip, clears the occupied gate, marks `refused` every copy that timed out in all three rounds, and — the follow-up of 2026-12-12 — queues the refused ladder (`Inherited::Refused` → `repair_refused`, now on `Mover`) for each of them; `repair_refused` reads the copy's own position first, so a single-copy set, or one whose refused entry was rolled back, returns to `in_sync` by a plain catch-up once the node answers, and otherwise resends from the in-sync source, refills a shard, or rebuilds. `project.rs`: `item_size_error` — a document whose item is over the cap gets `page.index_error`, its headings and mentions are skipped, a delete search item is emitted, and the rest of the job is projected. Tests added: in-module `one_oversized_item_is_rejected` (before: an item over ¼ of `REPL_ENTRY_BYTES` was accepted); `tests/recover.rs` `uncommitted_write_bounds_occupied_wait_and_refuses_timed_out_copy` (a write whose copies cannot take it — a paused copy, an unknown outcome — fails after 3 rounds, the lsn is no longer occupied, the next write proceeds, the copy that kept timing out is `refused`, and after it resumes it returns to `in_sync` without a takeover with the next write landing on both copies; before: the write never returned). Commits `9a6a8565` (the unit) and `b27a6bb4` (the follow-up: the first whole run of the `project` suite on the base showed the copy the bound refused staying out until a takeover — `mark_refused` only set the state and nothing started the ladder). After the follow-up, on the base: unit 79 + 24 + 6 + 11; the whole `project` suite 6 (134 s, `project_live` included — its graph-not-acked phase now fails after the bound and its copy comes back by the ladder) and the bound test; `recover` 93 passed whole on the branch before the follow-up. No stalls.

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

**Severity:** High. **Role:** Security. **When:** Latent (a `_repl_log.body`, `_layout_commit.items[]` entry, or `_layout_item.body` that is missing, not an object, a JSON `null`, or mangled by the `Display` fallback parser: hand edit, corrupt restore, an older writer). **Status:** 🟢 Done (2026-12-07, commit `2690ead2` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-07, commit `2690ead2`, the merge of `fdef50d0`).** One policy for all three tables: a stored body that does not parse fails the read, naming the row. `Body::from_logged` refuses parameters that are present but not an object. `link::query_logged` (new) reads `_repl_log`, `_layout_commit` and `_layout_item` rows without the `Display` fallback (`SELECT … <string> id AS id`), so a reply that does not convert is an error, never text to parse. `layout.rs`: `log_rows`/`entry_from_log` (new) and `entries_from_log` now return `Result` (`logged body at lsn {lsn} does not parse: …`, one log line per bad row; a `base` checkpoint and a `hole` still read); `tags_from_log` (new); `items_from`/`item_from` return `Result` (`logged item {key} does not parse`); `read_commits` and `ItemPages::next` name the row. `writer.rs`: `LaneCopy::catch_up` fails at the bad row after the entries before it landed, and the copy stays `lagging`; `Mover::repair_refused` propagates it; `report_lost` reads tags only, so a corrupt body can neither shorten the tag list nor block `lost`. Tests added: `src/layout.rs` `a_malformed_logged_body_fails_the_read`, `a_malformed_commit_item_fails_the_read`, `a_missing_logged_body_fails_the_read`, `a_log_read_that_is_not_rows_fails`, `tags_are_read_without_a_body`; `src/body.rs` `logged_params_must_be_an_object`; `src/link.rs` `a_record_id_row_is_not_json`; `tests/recover.rs` `a_malformed_logged_body_fails_the_catch_up`; `tests/layout_live.rs` `a_malformed_commit_item_fails_the_queue_rebuild`, `a_malformed_item_body_fails_the_refill`. Before the change: a `body: "garbage"` row became one entry with 0 statements; a malformed `_layout_commit.items[]` entry was dropped (`left: 1, right: 2`); non-object params were read as none; the catch-up returned `Ok` with the mangled `_repl_log:5` replayed as `{statements: []}` and the copy advanced; `Layout::open` returned `Ok` with the entry dropped; the refill failed with `logged body has no statements`, naming no key. After the merge: unit 64 lib (fault) + 23 `layout` + 6 `pure` + 2 venus-graph lib passed on the base; the three live tests re-run in the slot on the branch (1 + 2 passed); the agent's full suites `recover` 89, `layout_live` 57, `live` 13 passed (`.review-work/scale-audit/07-fixes/H3.md`). No stalls. Fix 1's "`report_lost` reads a tag range and fails the snapshot if it cannot" is H12's paged read, still open.

**Where:** [scale.md — item table](../scale.md#item-table), [scale.md — the log](../scale.md#the-log). Code: `entries_from_log` (`Body::from_logged(…).ok().unwrap_or_default()`), `items_from` (`filter_map(… .ok())`), `ItemPages::next` (`Body::from_logged(…)?`) in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::from_logged` in [body.rs](../../../../crates/surrealastic/src/body.rs); `link::query_json`, `surreal_display_json`, `Disp::parse_string` in [link.rs](../../../../crates/surrealastic/src/link.rs). The sibling paths `item_from` and `ItemPages::next` propagate the error; `entries_from_log` swallows it and `items_from` skips it.

**Affects.** Every catch-up, refill, replay, and queue rebuild: a copy reports a position whose data change never happened, a document never reaches search, or a shard with no copy left cannot be rebuilt.

**Flow.**

1. `catch_up` and `repair_refused` read rows through `query_json`, which falls back to `surreal_display_json` (a hand-written parser of SurrealDB `Display` text that does not handle escaped quotes) when `surrealdb::value::from_value` fails.
2. **The log: replayed empty.** `entries_from_log` drops the parse error; the entry keeps its lsn, fence, and tag with zero statements. `link::apply` passes `accept_sql("")`; the target writes the log row with `body: {statements: [], params: {}}` and advances `applied_lsn`. Later catch-ups from that copy propagate it, and every later takeover treats it as current. `verify_rows` samples only the first 50 rows per table, so it may never notice.
3. **The commit queue: skipped.** A malformed `_layout_commit.items[]` entry is silently dropped by refills, replays and queue rebuilds: the doc never reaches search and the cursor moves on.
4. **The item table: everything fails.** One malformed `_layout_item.body`: pages are read unfiltered before `Fill::holds(key)`, so the hard error fails every refill of every shard — a shard with no copy left cannot be rebuilt.

**Fix.**

1. Make a `from_logged` failure skip the row and fail the job (`anyhow::bail!("logged body at lsn {lsn} does not parse")`), as `ItemPages::next` already does. One policy for all three tables: refuse loudly (a `failed` copy, or a marked set, with a reason and one log line per bad row); never substitute an empty body and never skip silently. `report_lost` reads a tag range and fails the snapshot if it cannot ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point)).
2. For rows that carry bodies, drop the `Display` fallback (re-read with `from_value`, or a typed `take`), or make `Disp::parse_string` honour `\'` and `\"` and refuse on a leftover.
3. **Test:** unit: `entries_from_log(&json!([{"id":"_repl_log:5","fence":1,"tag":"t","body":"garbage"}]), 1)` returns no entry (today one entry with an empty body). Integration: after a catch-up over such a row the target's `_repl_log:5.body` is not `{statements: []}`. Live: corrupt one `_layout_item.body` on the commit set, wipe a shard; the refill names the key and marks the set, and a bad `_repl_log.body` is never replayed as empty.

**Trade-offs.** A copy or a set with one corrupt row stops instead of limping, and the operator gets the row id. That is the correct outcome.

**Merges:** scale-audit-skilled H6; scale-audit-v2 M7.

---

## H4. `verify_rows` splices table names a peer returns into SQL sent to other copies

**Severity:** High. **Role:** Security. **When:** Latent (a compromised or badly buggy copy that is the lowest node id among a set's in-sync copies, since `verify_rows` picks the reference in node order). **Status:** 🟢 Done (2026-12-12, commit `c9793a41` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** Code: `Mover::verify_rows` and `Mover::schema_info` in [writer.rs](../../../../crates/surrealastic/src/writer.rs), `guard::quote_ident` in [guard.rs](../../../../crates/surrealastic/src/guard.rs), `Cluster::maint_raw` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs), `link::raw` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Actual (2026-12-12, commit `c9793a41`).** `writer.rs`: `is_bare_ident` (`^[A-Za-z_][A-Za-z0-9_]*$`), `MAX_INFO_TABLES = 256`, and `filter_info_tables`; `Mover::verify_rows` and `Mover::schema_info` keep only bare-identifier names from the reference’s `INFO FOR DB` answer and cap them, logging once when names are skipped or truncated — a peer-returned name is never spliced into the SQL that `maint_raw` runs on every other in-sync copy. `cluster.rs`: `fault`-only seams `Cluster::set_fake_info_db` and `Cluster::take_maint_sql` for the test. Tests added: `tests/recover.rs` `verify_rows_ignores_injected_table_name` (the lowest-id in-sync copy returns a `tables` key shaped like `_layout_rids⟩ GROUP ALL; DELETE _repl:state; SELECT * FROM ⟨_layout_rids`; before: `injected DELETE reached healthy copy n28732`; after: the healthy copy keeps its `_repl:state` row and no `DELETE` reaches it); in-module `writer::tests::info_tables_allowlist_and_cap`. Commit `c9793a41` (the merge of `2a632b0c`, rebased over H6 and M1’s follow-up). After the merge: unit 88 + 25 + 6 + 12 on the base; on the rebased branch the live test and the whole `recover` suite passed (99, 293 s; `logs/H4-verify-2.log`). The base’s `live` and `recover` were run again after the merge (`logs/H4-merge-2.log`). No stalls.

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

**Severity:** High. **Role:** Security. **When:** Latent (a compromised source copy chosen as catch-up source, or an owner body that names a `_repl*` table). **Status:** 🟢 Done (2026-12-12, commit `37ede256` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** Code: `LaneCopy::catch_up`, `LaneCopy::snapshot`, `Mover::repair_refused` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `entries_from_log`, `replay_tail` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Body::from_logged`, `accept_sql` in [body.rs](../../../../crates/surrealastic/src/body.rs); `link::apply` and `link::run_body` in [link.rs](../../../../crates/surrealastic/src/link.rs); `http::import` in [http.rs](../../../../crates/surrealastic/src/http.rs). The denylist itself is tracked as [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns); this issue is the replay sink.

**Actual (2026-12-12, commit `37ede256`).** `body.rs`: `reject_repl_tables` (called from `accept_sql`, which stays a one-line hunk for M3), `reject_reserved_tables` — a statement whose first tokens name `_repl`, `_repl_log`, `_layout`, `_layout_item`, `_layout_commit` or `_layout_rids` is refused — and `accept_define_sql`, the `define()` head rule (`DEFINE` or `REMOVE` in every part) plus the reserved-table rule, for logged DDL. `link.rs`: `apply_past_the_gate` applies `accept_define_sql` to a `define` entry, and both apply paths run `accept_sql`. `layout.rs`: `entry_from_log` checks a stored non-empty `_repl_log.digest` against the body’s own and applies `accept_define_sql` to a `define` entry; `item_from` and `ItemPages::next` run `reject_reserved_tables` over logged item bodies. C1’s guard digest comparison already covers the replay and the resend (a mismatch is `__repl_divergent__`). Snapshot: `Config` gains `REPL_IMPORT_USER` (default `_repl_import`) and `REPL_IMPORT_PASS` (empty: the SurrealDB root password); `LaneCopy::snapshot` defines that user on the target’s namespace (`DEFINE USER IF NOT EXISTS … ON NAMESPACE PASSWORD … ROLES OWNER`, the name through `quote_ident`, the password with its quotes doubled) before the import; `http::import` signs in over `POST /signin` and sends `Authorization: Bearer` (on SurrealDB 2.7.0 `Basic` on `/import` authenticates root users only), and `validate_dump_file`/`validate_dump_line` refuse a dump line whose first tokens are `USE`, `DEFINE USER` or `REMOVE` (case-insensitive, comments skipped). Tests added: `body.rs` `accept_sql_refuses_repl_tables` (before: a `DELETE _repl:state` body passed) and the `define`-rule and dump-line unit tests; `http.rs` (`dump_lines_refuse_use_define_user_and_remove`, the `/signin` and `Bearer` request shape against a local `TcpListener`); `tests/recover.rs` `planted_delete_repl_state_is_refused_by_catch_up` (a planted `_repl_log` row whose body is `DELETE _repl:state;`: the target keeps its `_repl:state` row and the catch-up ends as a refusal). Commit `37ede256` (the merge of `254ccf38`, rebased over M1, L5 and the rest: one conflict, a test appended to `recover.rs`, both sides kept). After the merge: unit 86 + 25 + 6 + 12 and the live test on the base; on the rebased branch `recover` passed whole in one run (96, 271 s). No stalls. Carried, not changed: a password containing a quote is escaped for the `DEFINE USER` statement only; M2’s credential validation is where such a value should be refused at `Config::from_env`.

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

**Severity:** High. **Role:** Security. **When:** Latent (one corrupted or hostile copy in the read set, any copy). **Status:** 🟢 Done (2026-12-12, commit `7bedbad2` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (the fence is a high-water mark), recover review [L8](./recover-spec-review.md#l8-a-postgres-restore-stops-every-claim-until-the-fence-catches-up) (the raise exists for a Postgres restore). Code: `Writer::fence_read_set`, `fence_one`, `StoredFence` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Cluster::claim_with`, `Cluster::fence_past` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); `store::raise_fence`, `store::claim_lease` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Actual (2026-12-12, commit `7bedbad2`).** `store.rs`: `MAX_FENCE_JUMP = 1 << 20` and `MAX_LEASE_FENCE = i64::MAX - 1`; `fence_ceiling`/`checked_fence_raise` are enforced in `store::raise_fence` and in `claim_lease`’s own `fence + 1`, so a raise past `current + 2^20` or to `i64::MAX` fails the claim and leaves `repl_lease` untouched. `writer.rs`: `Writer::fence_read_set` checks the ceiling before it raises — a hostile stored fence fails the claim at once with an error naming the copy, the stored fence, the ceiling and the current fence (`FenceCopy::Stopped` carries the node); a copy that keeps answering the re-read with a moved `applied_lsn` is bounded per copy by `REPL_DOWN_MS` from its first `Moved`, then treated as unseen and the claim goes on with the rest. `cluster.rs`: `Fault::StateFence(i64)` and `Fault::StateMovingLsn` under `fault`. Tests added: `tests/recover.rs` `hostile_stored_fence_does_not_brick_lease` (before: the lease fence followed the copy to `i64::MAX − 1` and no later claim could succeed) and `moving_applied_lsn_does_not_hold_claim_forever` (before: the claim never returned); in-module `fence_ceiling_bounds_jumps_and_i64_max`. Commit `7bedbad2` (the merge of `9506881e`, rebased over the reverted base). After the merge: unit 87 + 25 + 6 + 12 and the two live tests on the base; the whole `recover` suite passed 98 of 98 on the branch (`H6-verify-4.log`), on the tree the merge produced. One timing flake on the way: `takeover` failed once in a whole run on a tree that also carried H16 (`H6-verify-2.log`) and passed in that run’s filtered re-run and in the whole run on the reverted base.

**Affects.** The wiki's lease can never change hands again (every later `claim_lease` overflows), or `Layout::open` never returns.

**Flow.**

1. `fence_read_set` parses `_repl:state.fence` from a copy; any value above the claim's fence becomes `StoredFence { stored }`.
2. `Cluster::claim_with` → `fence_past` → `store::raise_fence` sets `fence = GREATEST(fence, stored) + 1` with no ceiling; `FENCE_CATCH_UP_TRIES` bounds the number of raises, not their size.
3. A copy answering `i64::MAX − 1` puts the lease at `i64::MAX`. Monotonic and permanent: the next holder change computes `fence + 1`, which overflows, and every later claim errors until an operator edits Postgres.
4. In the same loop, a copy that accepts the fence write and then answers the re-read with a different `applied_lsn` yields `FenceCopy::Moved`; the loop skips its sleep while `moved` is true and has no iteration bound.

**Fix.** Follows [D5](#d5-what-bounds-a-peer-supplied-fence), taken.

1. Refuse to raise past `current + (1 << 20)` or past `i64::MAX - 1`; fail the claim with a clear error and leave the lease alone.
2. Bound `Moved` per copy by `REPL_DOWN_MS`, then treat the copy as unseen and continue with the rest, as `admit_unseen` does.
3. **Test:** a fault hook makes one copy's state read return `fence: 9223372036854775806`; assert `repl_lease.fence` stays far below `i64::MAX` and a second holder can claim after `expire_lease`. A copy whose `applied_lsn` changes on every read: assert `Layout::open` returns within `REPL_DOWN_MS + 1 s`.

**Trade-offs.** A genuine restore from a backup whose fence is more than the cap above the lease needs an operator; that is the right place for one.

**Decision:** [D5](#d5-what-bounds-a-peer-supplied-fence) taken.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) H5.

---

## H7. The health probe rejects hostnames and TLS URLs and needs an IP literal

**Severity:** High. **Role:** Cross-role. **Kind:** Design. **When:** Latent in dev; blocks the documented TLS and multi-host setup (any `repl_node.url` that is not a bare `IP:port` or `http://IP:port`: a container or DNS name, or the `wss://` form scale.md designs for production). **Status:** 🟢 Done (2026-12-12, commit `e6272590` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-12, commit `e6272590`).** Changed `crates/surrealastic/src/layout.rs` (`probe` / `node_ready` resolves hostnames via `ToSocketAddrs` within `PROBE_DIAL` 400 ms and speaks TLS with `rustls` + `REPL_TLS_CA` for `https://`/`wss://`), `crates/surrealastic/src/link.rs` (`dial` refuses `https://` downgrade and unknown schemes; `tls_config` refuses empty `REPL_TLS_CA`), `crates/surrealastic/src/store.rs` (`add_node`/`join_node` validate URL scheme), and `crates/venus-graph/src/allocation.rs` (`seed_nodes` validates URL scheme and logs probe mode). Added unit tests in `link.rs`, `layout.rs`, `store.rs`, and `allocation.rs`. Base unit tests (`logs/run-unit-3.log`: 92 + 25 + 6 + 12) and base sweep `logs/sweep-1.log` (`recover` 100/100, `live` 17/17, `query` 1/1, `layout_live` 58/58) passed.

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

**Severity:** High. **Role:** Architect. **When:** Live (a job over `REPL_ENTRY_DOCS` items or `REPL_ENTRY_BYTES` whose later chunk fails — above all a repeating error such as `key collision`). **Status:** 🟢 Done (2026-12-13, commit `00ee118b` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `00ee118b`).** Changed `crates/surrealastic/src/layout.rs` (`Layout::write` fans out each chunk's items under its own lsn immediately after that chunk commits; `commit_chunks` pre-validates within-job key collisions before chunk 1), `crates/surrealastic/src/body.rs` (`Body::boundary()` marks document boundaries and `Body::split_bytes` / `extract_statements` cut only at marked boundaries), and `crates/venus-graph/src/project.rs` (`project` marks `.boundary()` after each document). Added live test `layout_live::multi_chunk_collision_fans_out_committed_chunk` (failed before fix, passed after) and unit tests `body::tests::split_bytes_respects_document_boundaries`, `layout::tests::commit_chunks_rejects_within_job_key_collision`. Base unit tests (`logs/H8-merge-1.log`, `-1b`) and base live suites (`logs/M3-merge-2.log`, `-3.log`: `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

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

## H9. `serve` never reclaims a writer lease, opens layouts before the router and monitor, and one wiki's quorum wait blocks everything

**Severity:** High. **Role:** Architect. **Kind:** Availability. **When:** Live (two `serve` processes, or any writer that receives a real `fenced` reply or `StoredFence`; a start or restart while a majority of a wiki's graph nodes is `down`). **Status:** 🟢 Done (2026-12-14, commit `9631c04b` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-14, commit `9631c04b`).** Follows D10 and D11. Changed `crates/venus-graph/src/project.rs` (`serve` starts `Monitor` and `Router` before opening workspace layouts concurrently; `Served::reconcile_layouts` runs per-workspace lease reclaims concurrently on `config.renew` backoff), `crates/surrealastic/src/writer.rs` (`Writer::fence_read_set`/`load_set` allow `ack > 1` claims to return with `quorum_pending = true` when fewer than a majority answer within `config.down`; `Writer::resolve_quorum` completes the majority read/fence, election, and initial catch-up under `quorum_lock`; `Writer::write` gates on `resolve_quorum` and includes skipped `in_sync` copies in `settle_short` resend sets; `Mover::start` rejects unpinned catch-ups while `quorum_pending`), and `crates/surrealastic/src/layout.rs` (`Layout::open` spawns background `resolve_quorum`; `probe_set` and `verify_all` skip `quorum_pending` sets). Updated `crates/venus-graph/tests/graph_copies.rs::quorum_wait` for D11 and added `serve_returns_and_search_answers_without_graph_quorum` (before: failed with `Elapsed(())` in `H9-regression-1.log`; after: ok) and `serve_reclaims_writer_lease`. Base unit tests (`H9-merge-1.log`: 106 + 25 + 6 + 106 + 12) and all five whole base live suites passed (`H9-merge-2.log`: `graph_copies` 4/4; `H9-merge-3.log`: `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61).

**Where:** [README — Running `venus-graph serve`](./README.md#running-venus-graph-serve): "The others take a writer lease or `monitor` over within one lease (10 s) after a process stops" and "stands by for … any writer lease that expires". [scale.md — writer takeover](../scale.md#writer-takeover) step 2 ("fewer than that reachable: that set's writes wait"), [scale.md — failure detection](../scale.md#failure-detection) (Red: "writes wait, reads continue from any in-sync copy"). Code: `serve` in [project.rs](../../../../crates/venus-graph/src/project.rs) and `main` in [main.rs](../../../../crates/venus-graph/src/main.rs); `Writer::write` (bails "writer stopped" forever once `stopped` is set); `Monitor::run` (the only role that retries its lease); `Writer::fence_read_set`, `Writer::load_set` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Layout::open` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** Write availability per wiki after failover; `graph_jobs` consumption; reads and monitoring for every workspace during start-up and during a graph quorum outage.

**Flow.**

1. Process B starts while A holds `writer:{ws}`: `open_writer_with` returns `None`; `main` skips that slot every second. A dies. Nobody ever claims: `graph_jobs` rows accumulate until an operator restarts a process.
2. Variant: A is fenced. Its `Layout` stays alive with `stopped = true`; every job fails "writer stopped" and is released; nothing re-opens it (its background tasks keep running, [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)).
3. Start-up order: `serve` loops over `workspaces`, calling `open_writer_with` → `Layout::open` → `Cluster::claim` → `Writer::load_set` → `Writer::fence_read_set` for each workspace one after another, **before** calling `Monitor::start` or `Router::start`.
4. Two of three graph nodes are `down` and the third is up with an `in_sync` copy. `fence_read_set` loops without a deadline until `copies − ack + 1` copies answer: it only breaks early when `!any_answer`, and the surviving node *is* answering, so the claim never returns. One workspace whose graph set has only a reachable minority (the step-13 "Quorum wait" case at start) blocks `Layout::open` forever.
5. `serve` hangs inside the first affected workspace's `Layout::open`: `Router::start` never runs, so **no reads** (neither graph reads from the surviving copy nor search reads) are served by this process; `Monitor::start` never runs, so if this process was the monitor candidate, node states stop updating cluster-wide; subsequent workspaces in `VENUS_GRAPH_WORKSPACES` never claim their leases, even on healthy graph nodes; and the process never takes `monitor`.

```mermaid
sequenceDiagram
    participant S as venus-graph serve
    participant L as Layout::open (ws 1)
    participant G0 as :28730 (up)
    participant G4 as :28734 (down)
    participant G5 as :28735 (down)
    S->>L: open_writer_with(ws 1)
    loop every 20 ms forever
        L->>G4: read_one → Gone
        L->>G5: read_one → Gone
        Note over L: confirmed = {G0} (1 < 2), any_answer = true
    end
    Note over S: Never reaches ws 2, Monitor::start, or Router::start
```

**Fix.** Follows [D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true) and [D11](#d11-where-does-the-graph-quorum-wait-happen-on-restart), both taken.

1. In `main`, for each `None` or stopped slot, drop the layout and re-run `open_writer_with` on a backoff of at least `renew`, one attempt per workspace at a time; expose `Layout::is_stopped` ([D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true)).
2. `serve`: start `Monitor` and `Router` first, then open workspaces concurrently, so one blocked wiki cannot starve others; a workspace without a quorum waits in the background with its lease renewed, exactly as its writes wait ([D11](#d11-where-does-the-graph-quorum-wait-happen-on-restart)).
3. In `Writer::load_set` / `fence_read_set`, when `ack > 1` and a majority does not answer within `config.down`, allow the claim to finish with the set marked `quorum_pending` (no head chosen yet; writes gate on completing the majority read and fence before issuing an lsn) rather than blocking `Layout::open` forever. The `graph_copies.rs` `quorum_wait` test then asserts that the first *write* waits while reads succeed, instead of asserting that `open_writer_with` hangs.
4. **Test:** live: `serve(a)` then `serve(b)` for one workspace; drop A and expire the lease; assert within 15 s that `repl_lease.holder` is B and `project` on B's layout commits. Second: with only one graph copy reachable, `serve` returns and `search` answers within one lease while the open is still waiting.

**Trade-offs.** One claim statement per workspace per backoff while the lease is held elsewhere, the same cost the monitor already pays. Starting the monitor and router first has zero downside; gating writes instead of `Layout::open` also lets shards, probes, and placement run for that wiki while the graph quorum is out. If only the start-up order is changed, that wiki's shard probes, queue pump, and placement stay dormant until 2 graph nodes answer.

**Decisions:** [D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true) (what `Layout` and `serve` do once `writer.is_stopped()` is true) taken, [D11](#d11-where-does-the-graph-quorum-wait-happen-on-restart) taken (where the quorum wait lives).

**Merges:** scale-audit-v2 H2; graph-copies-review H2.

---

## H10. One gated socket per node serialises every wiki's writes and reads

**Severity:** High. **Role:** Performance. **When:** Live (the serialisation, the throughput bound, and cross-wiki interference from the first day; the timeout consequences need a busy or paused node — E12). **Status:** 🟢 Done (2026-12-12, commit `6f1a9079` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-12, commit `6f1a9079`).** Changed `crates/surrealastic/src/cluster.rs` (`Cluster::maint_conns` per-node maintenance pool `MAINT_POOL_SIZE = 4`, lazy-dialed, idle-first; `maint_conn`, `drop_maint_pool`, `Cluster::disconnect` clears both live and maintenance pools), `crates/surrealastic/src/writer.rs` (`LaneCopy::send` 8 s timeout starts after `conn.gate` is acquired; claim reads acquire `conn.gate` before the 400 ms `PROBE_DIAL` budget; `rederive_head`/`rederive_reachable`/`common_against` on maintenance pool with 2 s bound), `crates/surrealastic/src/router.rs` (`drop_node`/`spawn_query` drop only the maintenance pool, never the live write socket), and `crates/surrealastic/src/layout.rs` (catch-up, page reads, refill writes, retention, row verify on maintenance pool). Follow-up `28d65a6a` (merged `befe4407`) closed the `ack = 1` background-fill setup race in `recover.rs` (`ack_1_claim_reads_every_reachable_copy` and `takeover`). Base sweep `logs/sweep-1.log` passed whole: `recover` 100/100, `live` 17/17, `query` 1/1, `layout_live` 58/58.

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

**Severity:** High. **Role:** Cross-role. **When:** Live once a trim range covers more than a few thousand `_repl_log` rows (the first retention run after a restart, which deletes everything every copy has applied; the first run after a copy catches up from an outage; or a set past ~5 000 entries between runs). Latent for the age cut and the row verify on a long log. **Status:** 🟡 In progress (since 2026-12-21, implement-fixes, branch `fix/scale-audit-H11`). [Back to summary](#issues)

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

## H12. Whole-log reads on the claim and rebuild paths: `report_lost`, `log_fences(1..=tip)`, and `divergence_point`

**Severity:** High. **Role:** Cross-role. **Kind:** Scale. **When:** Live on any graph with a non-trivial history (graph logs are untrimmed before step 14); Latent for the cap and timeout consequences (a graph log past roughly 64 MiB, or past ~10⁵ entries for the 8 s timeout). **Status:** 🟢 Done (2026-12-12, commit `3af0aff3` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-12, commit `3af0aff3`).** Changed `crates/surrealastic/src/writer.rs` (`report_lost` reads `state_of` and pages `_repl_log:{from}..={end}` in `catchup_batch` windows from `common + 1` through `applied`, failing the snapshot on any unreadable page before calling `lost`; `fences_range` uses bounded `log_fences(from..=to)`; `tail_of`, `prefix_of`, `common_against` check the single tip row first and page downward in `catchup_batch` windows; `Tail::Unreadable` separated from `Tail::Disjoint` so `elect_reference` never treats unreadable as agreement; `divergence_point` pages downward in 500-row windows). Follow-up `2c7354b6` (merged `3af0aff3`) fixed `Writer::prefix_of` to page downward through the overlap after the tip check so interior fence mismatches (`layout_live::a_shard_prefix_is_the_whole_shorter_log`) are detected. Added live tests `recover::claim_on_large_history_checks_tip_first` (before: 1.15 s; after: ~100 ms) and `recover::report_lost_pages_only_the_divergent_tail`. Base unit tests (`logs/H12-merge-4.log`) and base e2e (`logs/H12-merge-5.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 59/59) passed.

**Where:** [scale.md — the log](../scale.md#the-log) ("range of ids is a key-range read in `lsn` order"), [scale.md — snapshot](../scale.md#snapshot) step 2, [scale.md — divergence](../scale.md#divergence) and [Detect](./divergence.md#2-detect) ("rows retention already deleted do not matter", found "walking down from that tip"), [scale.md — writer takeover](../scale.md#writer-takeover) step 4. Code: `report_lost` (`SELECT * FROM _repl_log;`), `Writer::fences_through` (`log_fences(…, 1, tip)`) with callers `tail_of`, `prefix_of`, `common_against`, `Mover::divergence_point`, `LaneCopy::snapshot` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `link::log_fences`, `link::dial` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Every claim of a non-shard set (`Layout::open`, every takeover), every divergent commit-set rebuild, `lost` and `GraphOwner::requeue`.

**Flow.**

1. A graph copy diverges at lsn `N` with `common = N − 1`. `LaneCopy::snapshot` acquires the copy's build lock (`copy_build`) and a node build slot (`build_slot`), exports the reference, and calls `report_lost`, which executes `SELECT * FROM _repl_log;`: every row and every `body` from lsn 1 through `N`, loaded into SurrealDB's response and deserialized in `entries_from_log`, only to keep `entry.lsn > common` and discard every field except `tag`.
2. Past the SDK's 64 MiB inbound message cap the read resets the connection (then [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) names it a refusal); below the cap, once the log exceeds what SurrealDB can serialize and send inside the 8 s `query_timeout`, `report_lost` errors. Either way the snapshot aborts, drops the export dump, releases the build slot, and leaves the copy `failed`, and every retry hits the same limit: a divergent copy of a large graph can never be rebuilt, a write short of `ack` waits in `settle_short` forever, and its lost jobs are never reported.
3. At a claim, `elect_reference` calls `tail_of` for `(candidate, other)` against each other copy in `read` (up to 2 pairs = 4 calls to `fences_through`); each runs `SELECT id, fence FROM _repl_log:1..={tip};` in a single unbounded query — six whole-log reads for three copies — while `common_point` needs only `lag + 1` rows and almost always returns after checking 1. With 500 000 untrimmed entries each call transfers hundreds of thousands of rows over WebSocket and builds a full `BTreeMap<i64, i64>`.
4. When the read fails, `tail_of` returns `Tail::Unreadable`, and `elect_reference` treats `Tail::Unreadable` identically to `Tail::Agree`: a longer divergent tip passes as "only behind" until its next write answers `divergent`.
5. `divergence_point` issues 2 queries **per lsn** in a loop up to 10 000 iterations: 20 000 round trips in the worst case.

**Fix.**

1. `report_lost`: `SELECT id, tag FROM _repl_log:{common + 1}..=` in `REPL_CATCHUP_BATCH` pages, parsed as `(lsn, tag)` directly without deserializing `body` through `entries_from_log`; fail the snapshot if a page cannot be read (what `lost` then receives is [M22](#m22-lost-cannot-re-run-the-lost-docs-in-production); D16 taken). Bounded O(tail) I/O instead of O(history).
2. `tail_of` / `prefix_of` / `common_against` / `divergence_point`: check the single tip row `_repl_log:{tip}` on both copies first (under the guard's `prev_fence` chain, matching `(tip, fence)` guarantees matching prefixes below `tip`); only on a mismatch page downward from the tip (`_repl_log:{tip − 500}..={tip}`) and stop at the first shared fence. Treat only a confirmed read as `Agree`.
3. **Test:** live on `graph`: 2 000 entries of 10 KB on a scratch commit set, one entry on B only under the old fence, take over on A with the snapshot held at `Export`; assert `lost` is called once with exactly that tag and the rebuild finishes under 2 s. Second: 20 000 small entries, B misses the last; time `cluster.claim` under 300 ms.

**Trade-offs.** More round trips when two logs share nothing (rare); bounded by `REPL_LOG_RETAIN`. Two 1-row reads on the fast path instead of two whole-table range reads; bounded memory and latency on large histories, and the silent `Unreadable → Agree` failure mode is removed.

**Merges:** scale-audit-v2 H4; graph-copies-review H1 and M1.

---

## H13. Catch-up reads a whole batch of bodies by count through the live socket, and a slice over 64 MiB resets the connection

**Severity:** High. **Role:** Security. **Kind:** Performance / OOM. **When:** Live (the gate hold and the memory copies on any catch-up); Latent (a slice over 64 MiB: 500 entries averaging more than ~128 KiB, or any large backlog of big docs). **Status:** 🟢 Done (2026-12-14, commit `f7d44d66` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-14, commit `f7d44d66`).** Follows D4. Changed `crates/surrealastic/src/config.rs` (`REPL_CATCHUP_BYTES`, default 16 MiB, validated with a minimum of 1, added to the one-time config log line), `crates/surrealastic/src/link.rs` (`link::MAX_MESSAGE_BYTES = 64 << 20` set explicitly as `WebsocketConfig::max_message_size` in `link::dial`; `log_sizes` sizes a count-page with `string::len(<string> body)` so no body crosses the socket; `sizes_from_rows`, `log_row_lsn`), and `crates/surrealastic/src/writer.rs` (`LaneCopy::catch_up` pages bodies in windows bounded by both `REPL_CATCHUP_BATCH` and `REPL_CATCHUP_BYTES` on the maintenance socket, always advancing at least one entry; `byte_windows`, `take_log_rows_rev` pop and drop each raw row once its entry is parsed). Tests added: `recover::catch_up_pages_large_entries_by_bytes` (20 entries of about 3.9 MiB; before: `I/O error: connection reset`, `H13-regression-3.log`; after: 5 windows `[(1,4),(5,8),(9,12),(13,16),(17,20)]` in 20 s, `H13-regression-4.log`) and unit tests in `config.rs`, `link.rs`, `writer.rs`. Also closed a pre-existing `settle_late` setup race in `recover::hole_replays_in_catch_up` with `until_state` (it failed on the base without H13, `H9-merge-2.log:129-134`). Base unit tests (`H13-merge-1.log`: 114 + 25 + 6 + 114 + 12) and base live suites (`H13-merge-2.log`: whole `recover` 104/104, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed. One timing flake on the branch (`query` `Spread 604 396` once, passed on re-run, `H13-e2e-7.log`, `H13-e2e-8.log`).

**Where:** [scale.md — catch-up](../scale.md#catch-up) ("at most `REPL_CATCHUP_BATCH` (500) entries per range read"), [scale.md — protocol](../scale.md#protocol) ("one connection per node per process, requests multiplexed"). Code: `LaneCopy::catch_up` (`SELECT * FROM _repl_log:{from}..={end}` with `end = from + 500`), `report_lost`, `log_fences`, `read_commits`, and `entries_from_log` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Conn`, `query_json`, and `dial` (`SdConfig::new()` with the SDK's default `max_message_size` of 64 MiB) in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Affects.** Any copy that falls behind on a set with large entries; the source node's shared connection, every live send on it, and every other set's entries to that node.

**Flow.**

1. A copy falls behind. Its catch-up reads `SELECT * FROM _repl_log:{from}..={from + 499}` from the source over `Cluster::conn`: the same cached WebSocket that carries live entries for every set this writer has on that node.
2. The batch is bounded by count only. Entries may be up to `REPL_ENTRY_BYTES` (4 MiB) each, so one read can be 2 GB of rows. Copy B, 20 entries of 3.9 MiB behind, reads `1..=20` (E4): the reply (about 78 MB) exceeds the SDK's 64 MiB inbound message cap, tungstenite reports a capacity error, and the SDK resets the connection and fails every in-flight request on it. The job returns `catch-up source read` and `finish` leaves B `lagging` with backoff. The same slice is retried forever: B stayed at `(0, 0, 1)` for the whole window with `catch_up_reads = [(1, 20)]`, while 17 entries (under the cap) caught up in 21 s.
3. Each retry also drops the source node's shared socket, failing live sends to every copy on that node.
4. Below the cap the batch is still materialised several times before the first entry is sent: the SDK `Value`, a clone of it for `from_value`, the `serde_json::Value`, the `rows.clone()` in `entries_from_log`, the parsed `Body` per entry, and the `logged()` JSON bound again on each send ([L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send)).
5. Meanwhile `Conn.gate` (one mutex per node) is held for the whole read: live entries to every other set on that node wait behind it, time out after 8 s, and their copies go `lagging`, which starts more catch-ups ([H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads)).
6. `report_lost` (whole log with bodies) and `log_fences(1..=tip)` (whole log) sit on the same gate; both are [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point).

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

**Severity:** High. **Role:** Architect. **Kind:** Scale. **When:** Live (every commit); Latent (weeks of `serve` on a 1 GB node cap). **Status:** 🟢 Done (2026-12-14, commit `2f90c8b5` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-14, commit `2f90c8b5`).** Implemented fixes 1 and 2 in `17ff8a87` (D9: `REPL_LOG_ALERT_BYTES` default 256 MiB, `Mover::retain` split via `TrimPlan::trim_log` so graph commit sets trim `_layout_commit` while keeping `_repl_log` whole; `Mover::alert_log_size`/`measure_log_size` alerts on bytes or entries) and fix 3 in `2f90c8b5` (D7: `push_manifest` omits item `body` from `_layout_commit.items`, `read_commits` reconstructs omitted bodies from `_repl_log:C` via `log_entries`/`item_bodies_from_entry`, and `Mover::retain` floors `_repl_log` trimming at `commit_through`; unit test `layout::tests::a_commit_queue_row_omits_the_body_and_the_log_still_has_it`). Fix 4 (the capacity note in the plan) is a document line for the last wave. Base unit tests (`logs/D7-base-unit-1.log`) and base live sweep (`logs/sweep-2.log`, `logs/sweep-3.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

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

**Fix.** Fix 2 follows [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14), taken. Fix 3 follows [D7](#d7-store-each-item-body-once-on-the-commit-set), taken 2026-12-13: `push_manifest` writes `items` without `body`, and `read_commits` fills a missing body from `_repl_log` at that lsn (`item_bodies_from_entry`). A row that still stores `body` is read as stored.

1. Measure bytes, not entries: `REPL_LOG_ALERT_BYTES` on the writer, checked from `_repl_log` row sizes at retention time (one aggregate on the maintenance connection), and count `_layout_commit` in the alert; alert on bytes or entries, whichever comes first.
2. Split `retain`'s early return: run the `commit_through` / `layout_commit_through` computation and the `DELETE _layout_commit:..=` for graph sets, keep `_repl_log` whole until step 14 ([D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) taken). Safe because a shard behind the oldest `_layout_commit` is refilled from `_layout_item` by design, and a point-in-time restore replays `_repl_log`, not the queue.
3. Until step 14, write `_layout_commit` items without the `body` and let a refill or a replay take the body of each key from the `_repl_log` row of that commit (one read per commit, paged). If that is too slow, keep the body in `_layout_commit` and drop the `_layout_item` upsert's copy from the log by making `_layout_item` a projection of `_layout_commit` ([D7](#d7-store-each-item-body-once-on-the-commit-set)).
4. Raise the graph node's share of the budget in the plan's capacity notes: the graph node holds graph rows plus four times the search projection's history, on the same 1 GB memory cap and 64 MB block cache as a search node.
5. **Test:** live with `trim_graph = false`: 20 commits on a scratch commit set, `layout.retain()`, `_layout_commit:1..=19` gone on every graph copy and `_repl_log` untouched.

**Trade-offs.** Fix 3 trades a read per commit on refill for 25 % less disk and log. Ranged deletes cost more round trips on a large backlog. None for the alert.

**Decisions:** [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) taken; [D7](#d7-store-each-item-body-once-on-the-commit-set) taken 2026-12-13 (the queue omits `body`; the log row of that lsn supplies it, and the log floor must not pass the oldest `_layout_commit` row).

**Merges:** scale-audit H4 (with its decision D1); scale-audit-v2 M1.

---

## H15. Commit chunking is quadratic in items and statements: past 256 items about 16 ms per item

**Severity:** High. **Role:** Performance. **When:** Live (seconds of CPU on a job of a few hundred real documents); Latent for the cliff (any job over `REPL_ENTRY_DOCS` 256 items or over 4 MiB — every real bulk job once the extraction board lands; the 300-doc fixture is the largest tested). **Status:** 🟢 Done (2026-12-12, commit `3425060d` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-12, commit `3425060d`).** Changed `crates/surrealastic/src/layout.rs` (replaced per-item `chunk_fits` cloning/rebuilding in `commit_chunks` with incremental `carry_bytes`/`batch_bytes` tracking via `chunk_item_bytes`, calling `finish_chunk` once per chunk; removed `chunk_fits`) and `crates/surrealastic/src/body.rs` (`extract_statement` collects `$name` tokens in one scan and looks them up in `source.params`, removing `contains_param`; `Body::split_bytes` tracks `current_bytes` incrementally). Added unit tests `layout::tests::commit_chunks_is_linear_on_4000_venus_shaped_items` (before: 74.35 s for 4,000 items / 38.33 s for 2,000 items; after: 1.71 s total) and `body::tests::split_bytes_is_linear_and_preserves_all_statements`. Base unit tests (`logs/H15-merge-1.log`, `logs/H15-merge-2.log`: 96 + 25 + 6) and base live suites (`logs/H12-merge-3.log`: `recover` 103/103, `live` 17/17, `query` 1/1) passed.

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

## H16. `NOTIFY repl_map` storms Postgres: every position write and 0-row update notifies, `place_all` runs per notice and stalls on serial drops

**Severity:** High. **Role:** Performance. **Kind:** Load. **When:** Live (any busy writer with the default `REPL_SWEEP_MS`; amplified with multiple workspaces and shards; the stall needs a removed node that is paused or unreachable). **Status:** 🟢 Done (2026-12-12, commit `a1d504e5` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) ("Postgres is written only when a copy changes state"). Code: `Writer::sweep_positions_except` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::set_copy_state`, `set_copy_position`, `add_joining_copy`, `remove_copy_row` and the statement-level triggers in [store.rs](../../../../crates/surrealastic/src/store.rs); `run_map_watch` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs); `spawn_reload`, `refresh`, `load_map` in [router.rs](../../../../crates/surrealastic/src/router.rs); `apply_nodes`, `place_all`, `place_set`, `watch_nodes` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `homes` / `ranking` in [place.rs](../../../../crates/surrealastic/src/place.rs).

**Actual (2026-12-12, commit `a1d504e5`).** `store.rs`: the `repl_map` triggers are row-level with `WHEN` guards (`OLD.state IS DISTINCT FROM NEW.state OR OLD.database IS DISTINCT FROM NEW.database OR OLD.reason IS DISTINCT FROM NEW.reason`, and the analogous conditions on the other tables), so a position sweep and a 0-row update never notify; `set_copy_positions` writes a set’s positions in one lease-fenced `UPDATE … FROM unnest(...)`; `map_fingerprint`. `writer.rs`: `sweep_positions_except` batches per set. `cluster.rs`: `run_map_watch` debounces the notices by 200 ms (`MAP_DEBOUNCE`) and `NodeSnap` carries `map_changed`; `Cluster::connect` sizes the pool (`max_connections(20)`, `acquire_timeout` a third of the lease, at least 1 s). `router.rs`: `refresh` skips `load_map` when `store::map_fingerprint` is unchanged. `layout.rs`: `apply_nodes` kicks placement only when a node’s state or membership changed or the map changed; `place_all` loads `pool_nodes` once per pool; `place_set` skips a steady state (same `copies`, `ack` and `pool_nodes` digest, nothing `joining` or unwanted) and computes `ranking` once per set (`place.rs` `homes_from_ranking`). Fix 5 (the database drops off the placement loop, under the copy build lock and `PROBE_DIAL`) was already C3’s and was verified, not redone. Tests added: `venus-graph/tests/monitor.rs` `sweep_does_not_storm_node_loads` (before: `H16: position sweeps caused 20 node_loads (want < 10)`); that file’s tests are serialized with a mutex. **History.** First merged as `d2f6b4b7`, reverted the same day in `888392e2`, re-landed as `a1d504e5` (the merge of `7c80331b` and `f56caa58`). The revert was the orchestrator’s error: `recover.rs` `shard_divergent` failed twice at the merged commit and passed twice at the commit before it, but an interleaved A/B then passed it 6 of 6 — three runs at each commit — and the agent found the mechanism, a setup race in the test (it writes two shards with `ack = 1` and waited only for shard 1’s copies before dropping the layout). A second race surfaced on the way: `takeover` armed its send hold before copy B had applied entry 3, so the hold could catch entry 3 (`:28732 2, held 1`). Both are closed in the tests by `f56caa58` (`shard_divergent` waits for both shards’ copies; `takeover` waits for B at 3 before arming `HoldSend`). On the re-landed tree, which the merge reproduces byte for byte: unit 88 + 25 + 6 + 12; `recover` 99 of 99 in one run and `live` 15 of 15 (`logs/H16-verify-3.log`, `H16-merge-3.log`); `third_node` 2; the `monitor` suite — this unit’s test passed and `monitor_live` failed with the message it fails with on the untouched base (`suspect` before three missed probes: false misses from the 400 ms probe bound on a loaded machine; pre-existing, `99-integration.md`). One more timing test failed once in a whole run on this unit’s tree and passed in its other whole runs: `a_one_off_body_error_is_not_a_refusal` (also once on an H16-free tree, L5’s). No stalls. **Follow-up (`5ae630ee`, the merge of `976d9e6`).** The re-land was verified on `recover`, `live`, `third_node` and `monitor` but not on `query`, which failed on the base: `router.rs` `refresh()` returns early on an unchanged `map_fingerprint`, and it is also the path that re-applies the router’s in-memory `overrides`/`node_urls` — so `Router::reload`, `testing_copy_urls` and `testing_node_url` never reloaded once the fingerprint was set, and a URL redirected by one scenario stayed in the map into the next (`query_live` “Graph floor”, both shards `behind`; found through H10, `logs/H16-merge-4.log`). Production maps are empty, so the skip was safe there. The three reload seams now clear the fingerprint first; `query` passed 1 of 1 and `live` 15 of 15 on the merged tree (`logs/H16-e2e-12.log`, `-13.log`).

**Affects.** Postgres, every process's router, and every layout in the process, on a busy cluster; placement latency when a node fails.

**Flow.**

1. The `repl_map` triggers on `repl_node`, `repl_set`, `repl_copy`, and `layout_db` are `AFTER … FOR EACH STATEMENT` with no row filter, so a statement that changes no rows notifies too: `set_copy_state` filters `state <> $3` and still notifies when the state is unchanged. Every `REPL_SWEEP_MS` the position sweep stores each moved copy's position with `set_copy_position`, and each of those writes notifies, although `applied_lsn` is a cache.
2. `run_map_watch` wakes on every notice (even a copy-state change on an unrelated wiki), runs `load_node_ages`, and broadcasts a new `NodeSnap` to every `Layout` in the process. The router runs `load_map`: three queries over the whole `repl_set`, `repl_copy`, and `layout_db`, then rebuilds the map.
3. `watch_nodes` calls `apply_nodes`, which calls `self.place_kick.notify_one()` unconditionally, even when zero `repl_node` rows changed state. `apply_nodes` also kicks placement on every node snapshot: every second while any node is down.
4. For every set of every workspace, `place_all` runs `place_set` serially: 3 Postgres queries per set (`load_set`, `pool_nodes`, `load_copies`) — `3 × sets × workspaces` queries on every single notice. A 64-shard layout at a few writes per second moves about 130 copies per sweep: 130 notices per 30 s per layout, each costing a full serial pass, for a map that did not change in any way these readers use.
5. Feedback amplification: any `add_joining_copy` or `remove_copy_row` inside `place_set` triggers another `NOTIFY repl_map`, causing another full sweep across all layouts.
6. When a copy is removed, `place_set` awaits `remove_database` and `built_databases` inline (`cluster.conn` has an 8 s query timeout and no short `PROBE_DIAL` bound). If the removed node is paused or unreachable (for example `remove_node` on a dead host whose TCP packets drop), `place_all` stalls for 16+ seconds per removed copy before processing the next set or reacting to another node failure.
7. Inside `place_set`, `place::homes(set_id, copies, &members)` calls `ranking(set_id, &members)` (hashing every member with xxh3, allocating, and sorting), and then every `replaced(home)` calls `place::ranking` again inside the loop: the entire member list is re-hashed and re-sorted once per replaced home, on this post-notice loop.
8. The notices share the default `PgPool` (sqlx default 10 connections) with `renew_lease`; a burst can hold every connection, and a renew that waits past the 10 s lease stops the writer.

`Notify` merges kicks, so passes do not queue up without limit; each burst still costs one full serial pass over every set of every layout.

**Fix.**

1. Make the `repl_*` triggers row-level with `WHEN (OLD.state IS DISTINCT FROM NEW.state OR OLD.database IS DISTINCT FROM NEW.database OR OLD.reason IS DISTINCT FROM NEW.reason)` (analogous conditions on the other tables), so position writes and 0-row updates never notify.
2. In `apply_nodes`, only kick `place` when a node's state or membership actually changed, or when `repl_set` / `repl_copy` changed for this layout's sets (pass the `NOTIFY` table payload, or compare `NodeSnap` rows before kicking).
3. In `place_all`, load `pool_nodes` once per pool instead of once per set; cache the last `(set.copies, set.ack, pool_nodes digest)` and skip `place_set` when nothing changed and no copy is `joining` or unwanted. Compute `ranking` once per set in `place_set` and derive `homes` and the replacements from the same ranked slice.
4. Debounce in `run_map_watch` (drain for 200 ms, read once); let `refresh` skip when the snapshot fingerprint (`store::copy_fingerprint`) is unchanged.
5. Spawn best-effort `remove_database` / `built_databases` cleanup in a bounded background task (with a short dial timeout like `PROBE_DIAL`, under the copy build lock, [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)) so a dead or paused node never stalls placement for other sets.
6. Size the pool (`PgPoolOptions`: `acquire_timeout` under a third of the lease, enough connections for a reload burst) or give leases their own small pool. Batch the sweep's writes into one `UPDATE … FROM unnest(...)` per set.
7. **Test:** monitor harness with `sweep = 1 s`: write 20 entries, sleep 3 s, assert `cluster.node_loads()` stays under 10 (today it grows by at least the moved copies per sweep). Live: with one removed node paused, a `place_all` pass over several sets finishes within a probe interval and the later sets are still processed.

**Trade-offs.** Row-level triggers fire per changed row (state changes are rare); the debounce adds up to 200 ms to map propagation, inside the 30 s tolerance. Background cleanup means a removed node's database may take a moment longer to disappear on disk; tests that inspect databases immediately after removal already poll via `wait_for`, or only check `repl_copy`.

**Merges:** scale-audit-skilled M6; scale-audit-v2 L7 (the trigger and placement bullets); third-node-issues H1 and L5.

---

## H17. Draining below `copies` zones silently shrinks redundancy

**Severity:** High. **When:** Live. **Status:** 🟢 Done (2026-12-13, commit `12aff4b3` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `12aff4b3`).** Changed `crates/surrealastic/src/layout.rs` (`Inner::place_set` counts `wanted_in_sync` across non-replaced wanted nodes; when an unwanted copy's node is not `removed` and either the node is `draining` or the copy is `in_sync`, keeps the copy and logs a warning once per set if `wanted_in_sync < set.copies`, preserving `remove_node` as the force path). Added live regression test `layout_live::drain_below_copies_keeps_copy_until_remove_node` (failed before fix, passed after). Base unit tests (`logs/H17-merge-1.log`) and base live suites (`logs/M3-merge-2.log`: `recover` 103/103, `live` 17/17; `logs/M3-merge-3.log`: `query` 1/1, `layout_live` 61/61) passed.

**Where:** [plan.md step 12](./plan.md#12-step-third-node) ("Do not: Remove a copy before its successor is `in_sync`"), [scale.md — replacement and join](../scale.md#replacement-and-join). Code: `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs) and `homes` / `ranking` in [place.rs](../../../../crates/surrealastic/src/place.rs).

**Flow.**

1. Suppose a 3-node search cluster (`copies = 2`) has two nodes drained at once, or a 3-node graph cluster (`copies = 3`, `ack = 2`) has one node drained with no 4th graph node present.
2. `homes(set_id, set.copies, &members)` excludes `draining` and `removed` nodes. With only `k < set.copies` eligible zones left, `homes` returns only `k` nodes (e.g., 1 search node, or 2 graph nodes).
3. `wanted` has length `k < set.copies`. `place_set` checks:
   `let ready = wanted.iter().filter(|node| !replaced(node)).all(|node| copies.iter().any(|c| &c.node_id == node && c.state == "in_sync"));`
4. Because the remaining `k` nodes already hold `in_sync` copies, `ready` evaluates to `true` even though no successor was created for the draining copy.
5. `place_set` deletes the draining copy row and drops its database. The set now has fewer than `copies` copies permanently (health stays yellow, or on a 2-of-3 graph set draining two nodes drops it to 1 copy and stops all graph writes).

**Fix.** Follows [D12](#d12-should-draining-remove-a-copy-when-no-spare-zone-exists-to-preserve-setcopies), taken.

1. Before removing an unwanted copy of a `draining` node (or any unwanted copy that is still `in_sync`), require that `wanted` contains at least `set.copies` non-replaced `in_sync` copies (i.e. a real successor exists and is `in_sync`), not merely that all elements of a shrunk `wanted` list are `in_sync`.
2. Log a clear warning when a `draining` node cannot shed a set because too few zones remain to preserve `set.copies`; an operator who intentionally wants to force the node out anyway uses `remove_node`.

**Decision:** [D12](#d12-should-draining-remove-a-copy-when-no-spare-zone-exists-to-preserve-setcopies) taken.

**Trade-offs.** See [D12](#d12-should-draining-remove-a-copy-when-no-spare-zone-exists-to-preserve-setcopies). A drain with no spare zone stalls cleanly (preserving redundancy and alerting the operator) instead of silently deleting the copy.

**Source:** [third-node-issues](./third-node-issues.md) H2.

---

## H18. New and replacement copies join by full log replay instead of snapshot, and `ack` rises before they finish

**Severity:** High. **Role:** Architect. **Kind:** Scale. **When:** Live (any set whose log has not been trimmed past lsn 1: every join and delayed replacement on an active wiki, all graph sets before step 14, search sets with `REPL_LOG_RETAIN = 1M`; a live 1-to-3 graph scale-up). **Status:** 🟢 Done (2026-12-18, commit `93001702` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-18, commit `93001702`).** Functions: `LaneCopy::catch_up` (`writer.rs`) — once the source is resolved, an empty copy on a non-rebuild job reads the source's `_repl:state` and takes `snapshot(.., needed = 1)` when `source_at > 0 && (joining || source_at > REPL_CATCHUP_BATCH)`, then replays from `L0 + 1`; `CatchUp.joining` (new: `copy.state == "joining"` at `Mover::start`, `false` at `Mover::rebuild`); `Layout::place_set` (`layout.rs`) calls the new `promote_ack` for a set in the `graph` pool whose `ack < copies / 2 + 1` — one `UPDATE repl_set SET ack = $majority … WHERE … AND (SELECT count(*) FROM repl_copy WHERE state = 'in_sync' AND node_id = ANY($counted)) >= $majority RETURNING ack`, then `Writer::refresh_policy`; `graph_copies_pool` (`venus-graph/src/allocation.rs`) raises `copies` only. Search sets are never promoted (they ack on one copy by design). Tests added: `crates/surrealastic/tests/recover.rs::a_joining_copy_starts_from_a_snapshot` — before the change: `snapshots() == 0`, `reads [(1, 500)]` (`07-fixes/logs/H18-regression-1.log`); `a_wiped_copy_of_a_long_set_starts_from_a_snapshot` — before: `reads [(1, 500), (501, 1000), (1001, 1002)]`; `crates/venus-graph/tests/graph_copies.rs::ack_follows_the_copies` (in `graph_copies_live`) — before: the suite red at `build_env_with`, `(3, 2)` for `(3, 1)` (`H18-regression-2.log`); after: all ok. Tests changed: both raise scenarios take a workspace whose one graph copy is homed on node 0 (`ws_homed_on_node_0`; for about one process id in three the open itself places the second copy on 4 or 5, and `ack` 2 at once is then right — the cause of the red `H18-regression-4.log`); `layout_live::an_aborted_joining_copy_is_removed` holds the spare's fill at its snapshot, where it held a send. **Measurement (fix 5, in the whole `recover` run `H18-e2e-2.log`):** `a_joining_copy_starts_from_a_snapshot` — the reference replay of 1 000 entries 1.247 s; the snapshot at `L0` 1001 then the replay of 5 entries 442 ms, 2.8 x faster; Mac16,5 (M4 Max, 16 cores), macOS 26.6.2, rustc 1.98.1, 2026-12-18, the shared e2e slot (`H18-regression-3.log` alone: 1.187 s vs 447.7 ms). Commit `c3a2cd73` (rebased over M24), merged `93001702`. After the merge on the base: unit 122 + 25 + 6, 122 (fault), 14 venus-graph (`H18-merge-1.log`); whole `graph_copies` 4/4, `recover` 113/113, `live` 18/18, `query` 1/1, `layout_live` 70/70 in one pass (`H18-merge-2.log`). No stalls. Fixes 3 and 4 (scale.md, plan.md step 13, README) are document lines for the last wave. **Not done, recorded for follow-ups:** in D14's `ack 1` window a claim whose only member misses the state read while empty `joining` copies answer concludes a restart and flips the shard epoch (`H18-regression-8.log`; the `hold_state` variant of `joining_copies_do_not_form_the_quorum`, kept at `git show e9a2ee4c:crates/venus-graph/tests/graph_copies.rs`, is its regression test — C2/D8 mechanics); `start_catch_up` on a set at head 0 marks a joining copy `in_sync` at 0; `ensure_wiki_pool` homes a fresh wiki on node 0 through a static member list while placement may home it elsewhere.

**Where:** [plan.md step 12](./plan.md#12-step-third-node) ("a `joining` copy is filled by snapshot from an in-sync copy plus catch-up"), [plan.md step 13](./plan.md#13-step-graph-copies) ("The new copies join by snapshot from :28730 plus catch-up"), [scale.md — replacement and join](../scale.md#replacement-and-join), [README — running `venus-graph serve`](./README.md#running-venus-graph-serve) ("Raising it later is in place: the new copies join by snapshot"). Code: `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `LaneCopy::catch_up`, `Writer::refresh_policy`, `Writer::load_set` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `set_graph_copies` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs).

**Affects.** Join and replacement time on active wikis; every graph write during a 1-to-3 scale-up.

**Flow.**

1. A wiki has run on 1 graph copy (`:28730`) with 100 000 commits (graph logs are not trimmed: `trim_graph = false`; search sets retain up to `REPL_LOG_RETAIN`, 1 000 000 entries / 24 h). A third search node joins, a replacement is placed after `REPL_REALLOCATE_DELAY_MS`, or an operator raises `GRAPH_COPIES=3` (`set_graph_copies`), which immediately updates `repl_set` to `copies = 3, ack = 2`.
2. `place_set` inserts a `joining` row and calls `writer.start_catch_up(set_id, node)` with `rebuild: false`. On a scale-up it first calls `writer.refresh_policy(&set)`, raising the writer's live `ack` from 1 to 2 while only 1 copy is `in_sync`.
3. `LaneCopy::catch_up` reads `applied = 0` on the new copy, runs `ensure` + schema, and reads `_repl_log:1..=500` on the source copy. A snapshot is triggered only when that range read returns empty (lsn 1 already trimmed), so unless the source has trimmed lsn 1 it never snapshots: it replays up to 1 000 000 historical transactions one by one over WebSocket, rebuilding superseded versions of every doc repeatedly, instead of one `/export` + `/import` of the current state.
4. With `ack = 2` and one `in_sync` copy (plus 2 `catching` copies whose lanes are busy behind the replay), the next live write commits on node 0, enters `settle_short`, occupies its lsn, and blocks **all writes** to the wiki until at least one copy finishes replaying all 100 000 entries. If the writer restarts mid-join, `load_set` enters the fill loop and replays the joining copies sequentially inside the claim while `at_head < ack`.
5. Separately, for delayed replacement: `replaced(home)` checks `node.state == "down" && node.age >= delay`, where `state_at` is when the monitor moved the node from `suspect` to `down` (`REPL_DOWN_MS` after the last good probe). The actual grace window before replacement starts is `REPL_DOWN_MS + REPL_REALLOCATE_DELAY_MS` (70 s at defaults, not 60 s), and a long pause past that window still triggers full replacements across every shard on the node, which are thrown away as soon as the node resumes.

**Fix.** Follows [D14](#d14-when-does-ack-move-from-1-to-2-as-copies-join), taken, and [D13](#d13-how-should-a-joining-copy-at-applied_lsn--0-be-filled), taken 2026-12-13. An empty copy snapshots when the source is more than `REPL_CATCHUP_BATCH` ahead, a `joining` copy snapshots whenever the source is past 0, and a short empty copy that is not `joining` replays from 1. The catch-up change is not in the code yet.

1. In `LaneCopy::catch_up`, when `applied == 0` and `to > REPL_CATCHUP_BATCH` (or always for `joining` when `to > 0`), jump straight to `self.snapshot(...)` from an in-sync copy and replay only `L0 + 1..=to`. One change closes the step 12 and step 13 cases ([D13](#d13-how-should-a-joining-copy-at-applied_lsn--0-be-filled)); it respects `REPL_MAX_BUILDS_PER_NODE`.
2. Do not raise `ack` to 2 until at least 2 copies are `in_sync`: raise `copies` first, then promote `ack` atomically once `place_set` observes `in_sync` copies `>= target ack` ([D14](#d14-when-does-ack-move-from-1-to-2-as-copies-join)).
3. Document in [scale.md — replacement and join](../scale.md#replacement-and-join) that `REPL_REALLOCATE_DELAY_MS` runs after the node enters `down` (total time from the last good probe is `REPL_DOWN_MS + REPL_REALLOCATE_DELAY_MS`).
4. Update [plan.md step 13](./plan.md#13-step-graph-copies) and the README if small sets still replay below the threshold.
5. **Test:** live: a scratch set with more than `REPL_CATCHUP_BATCH` entries, then a `joining` copy: assert one export/import (`cluster.exports()` is 1) and a catch-up that starts at `L0 + 1`, finishing in a fraction of the replay time. Scale-up: `set_graph_copies(ws, 3)` on a writing wiki; assert writes never wait and `repl_set.ack` becomes 2 only when two copies are `in_sync`.

**Trade-offs.** Exporting + importing a snapshot takes a build slot (`REPL_MAX_BUILDS_PER_NODE`) and briefly doubles disk on the target node, which is already budgeted by the design. Replaying below a small threshold avoids HTTP export overhead for tiny or fresh wikis. During the join window durability remains 1-of-1 (same as before the scale-up started); the moment a second copy reaches `in_sync`, `ack = 2` engages without operator intervention.

**Decisions:** [D14](#d14-when-does-ack-move-from-1-to-2-as-copies-join) taken; [D13](#d13-how-should-a-joining-copy-at-applied_lsn--0-be-filled) taken 2026-12-13. The catch-up change in fix 1 is not in the code yet.

**Merges:** third-node-issues H4; graph-copies-review H4.

---

## H19. A `divergent` reply before ack rebuilds inline on the write path

**Severity:** High. **When:** Live. **Status:** 🟢 Done (2026-12-12, commit `ec782d1c` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — write path](../scale.md#write-path) ("the ack waits for the `ack`-th fastest copy, not the slowest"). Code: `Writer::write`, `Mover::settle_short`, and `Mover::note_out` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Actual (2026-12-12, commit `ec782d1c`).** Changed `crates/surrealastic/src/writer.rs` (`LaneCopy::send` marks a `divergent` copy `failed` immediately and hands the rebuild off the write path so the write returns as soon as `ack` healthy copies commit). Follow-up `67cc59c3` (merged `ec782d1c`) closed two test races (`shard_divergent` in `recover.rs` and `failover` `map_membership` in `query.rs`). Base sweep `logs/sweep-1.log` passed whole: `recover` 100/100, `live` 17/17, `query` 1/1, `layout_live` 58/58.

**Flow.**

1. Three graph copies (`ack` 2): nodes 0 and 4 are healthy and at the head; node 5 holds a divergent tip from an earlier takeover.
2. `Writer::write` sends entry `n` to all three copies and polls `replies` in a loop.
3. Node 5 replies `divergent` first (fast — a guard `THROW` does no data write or fsync, while nodes 0 and 4 are committing).
4. The `Reply::Out` arm calls `self.mover.note_out(set_id, &node, entry.lsn).await` **inline inside the reply loop**.
5. `note_out` runs `common_against`, marks node 5 `failed`, and awaits `self.rebuild(set_id, node).await` — a full HTTP `/export`, `/import`, database switch, and catch-up tail.
6. The replies from nodes 0 and 4 sit unpolled in `replies` for the entire duration of the snapshot (seconds to minutes on a real graph). The write stalls even though `ack` (2 of 3) was already satisfied milliseconds after send.
7. The same inline `self.note_out(...).await` sits in `Mover::settle_short`.

```mermaid
sequenceDiagram
    participant W as Writer::write
    participant G0 as :28730 (commits in 5 ms)
    participant G4 as :28734 (commits in 5 ms)
    participant G5 as :28735 (divergent)
    W->>G0: entry n
    W->>G4: entry n
    W->>G5: entry n
    G5-->>W: divergent (1 ms)
    Note over W: calls note_out → rebuild().await inline!
    G0-->>W: ok (5 ms, queued unpolled)
    G4-->>W: ok (5 ms, queued unpolled)
    W->>G5: export + import + switch (minutes)
    Note over W: finally polls G0, G4 and returns Ok(n)
```

**Fix.**

1. In `Mover::note_out`, mark the copy `failed` (with `common` for non-shards) and dispatch the rebuild/refill via `spawn_repair(self.clone(), set_id.to_string(), node.to_string(), kind)` instead of awaiting it inline.
2. Compute `common_against` inside the spawned repair task (before `rebuild`), so even the log reads for `common` do not sit on the write's critical path.

**Trade-offs.** None on correctness: the copy is already marked `failed` before `note_out` returns, so no subsequent write targets it and readers stop using it after `NOTIFY repl_map`. The write returns as soon as the 2 healthy copies commit.

**Source:** [graph-copies-review](./graph-copies-review.md) H3.

---

## M1. Degenerate map rows: `ack = 0` acks a write with nothing committed, `shard_count = 0` panics

**Severity:** Medium. **Role:** Security. **When:** Latent (operator SQL, a restored backup, `upsert_set` misuse, or the public `Cluster::upsert_set` / `upsert_layout`; Venus's own writers always write `ack ≥ 1`). **Status:** 🟢 Done (2026-12-12, commit `b753269d` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (`copies`, `ack`, `shard_count` have no stated bounds). Code: the DDL in [store.rs](../../../../crates/surrealastic/src/store.rs) (no `CHECK` constraints), `Writer::write` (`committed.len() >= ack as usize` with `ack = set.row.ack`), `Writer::refresh_policy` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `store::load_set`, `upsert_set`, `upsert_layout` in [store.rs](../../../../crates/surrealastic/src/store.rs); `read_set_need`, `shard_for` (`key.rem_euclid(shard_count as i64)`), `Layout::open`, `Layout::read`, `fan_out`, `place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Actual (2026-12-12, commit `b753269d`).** `store.rs`: `validate_set` in `load_set` and `Cluster::upsert_set` refuses `ack < 1 || ack > copies.max(1)` and `copies < 1`; `validate_layout` in `load_layout`/`upsert_layout` refuses `shard_count < 1` and a set `shard_count_next < 1`; each error names the row and the value. `writer.rs`: `effective_ack` clamps the ack to `1..=copies.max(1)` in `Writer::write`; `refresh_policy` ignores an invalid policy row with a log line. `layout.rs`: `shard_for` and `shards_for` return `Result` (`invalid shard_count … (must be >= 1)`) and every caller propagates it (`fan_out`, `read_fill`, `replay_tail`, `Fill::holds`, `group_items`, `open_shards`); `router.rs` propagates it in `set_for_key` and `read_layout` — a bad row fails the operation with a named error where it used to panic inside a `JoinSet`. `allocation.rs`: `graph_copies_pool` refuses `copies < 1`. DDL, dropped and re-added in `migrate`: `repl_node_weight_check (weight >= 0)`, `repl_set_copies_ack_check (copies >= 1 AND ack >= 1 AND ack <= copies)`, `layout_db_shard_count_check (shard_count >= 1 AND (shard_count_next IS NULL OR shard_count_next >= 1))` — a restored backup with bad rows fails the migration with the constraint name. Tests added: `tests/layout.rs` `shard_for_zero_returns_err` (before: `attempt to calculate the remainder with a divisor of zero`); `tests/layout_live.rs` `degenerate_map_rows_are_refused` (E8: `ack = 0` refused at `upsert_set`; the `CHECK`s; `ack = 0` with `RejectBodyAlways` on every copy returns `Err` where it returned `Ok` with nothing committed; `shard_count = 0` makes `Layout::open` return `Err` where it panicked; `migrate` fails loudly on bad rows); in-module validator and clamp tests. Commits: first merged as `37af5c24`, **reverted** in `17a6b958`, re-landed as `b753269d` (the merge of `d3f12c55` and `10663d0e`). The revert rested on a bisect the orchestrator misread: `third_node` failed after the merge and passed before it, but the cause was test order — C3’s test `serve_reconcile_reclaims_expired_lease_and_projects` left its `search:reconcile…` rows in the shared Postgres, and when it took the harness gate first the search pool of the next test could not turn Green. M1’s agent found that (`M1.md`, Attempt 2); `10663d0e` makes that test drop its layouts and delete its rows before releasing the gate. After the re-land, on the base: unit 83 + 25 + 6 + 12; `third_node` 2 (both tests in one run, 69 s), the live test, `query` 1 (105 s) and `layout_live` 58 (230 s) passed whole. Timing flakes met under the load of that diagnosis and passed whole on the base: `third_node` “Restart in delay” once (a node restart of 7 s against a 6 s delay); `query` “Failover”, “Timeout eject”, “Map reload” in three runs (`M1-e2e-10` … `-12`). **Follow-up (`8a2c0217`, the merge of `fe3dd9ea`).** The validator had a consequence neither the agent’s nor the orchestrator’s checks ran: the `live` suite’s `lease` test built its fixture with `scratch(&cluster, 1, 0)` — a zero-copy set, fine for a lease-only test — and `validate_set` refused it (`set … has invalid copies 0 (must be >= 1)`; 16 of 17 in `live`, found through H10). The validator is right by this issue’s fix; the fixture now uses one copy. `live` passed 15 of 15 on the merged tree (`logs/M1-e2e-13.log`, and again on the base, `logs/M1-merge-7.log`).

**Affects.** Ack correctness, set liveness, every keyed read, placement.

**Flow.**

1. `load_set` reads `ack: i32` with no range check and the DDL has no `CHECK` on `ack`, `copies`, or `shard_count`.
2. `ack = 0`: `committed.len() >= 0` after the first reply of any kind → `write` returns `Ok(1)` with no copy committed, `_repl:state` at 0, no log row, and the only copy `refused` (E8a); the job is marked done; the next write gaps on every copy. With `ack < 0` the cast wraps to a huge `usize` and every write waits forever (every lsn stays `occupied`).
3. `ack > copies`: the claim waits for a quorum that cannot answer ([H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)).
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

**Severity:** Medium. **Kind:** Security / hardening. **When:** Latent (operator-controlled input — a mistake rather than an attack; a `⟩` or CR/LF in a map name). **Status:** 🟢 Done (2026-12-14, commit `870c7659` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-14, commit `870c7659`).** Changed `crates/surrealastic/src/guard.rs` (`quote_ident` returns `Result` and fails closed on empty names, `⟨`/`⟩`, and control characters; `guard::script` propagates), `crates/surrealastic/src/link.rs`, `writer.rs`, `layout.rs` (the 13 `script`/`quote_ident` callers propagate; a refusal on the write path is `Reply::Refused` and nothing is sent), `crates/surrealastic/src/http.rs` (`Request::new`/`new_json` validate header values and the request line; `parse_endpoint` refuses an authority with whitespace or control characters), `crates/surrealastic/src/config.rs` (`Config::try_from_env`/`try_from_lookup` refuse control characters in `SURREAL_USER`/`SURREAL_PASS`/`REPL_IMPORT_USER`/`REPL_IMPORT_PASS`, `:` in `SURREAL_USER`; `from_env` panics with the refusal), `crates/surrealastic/src/store.rs` (`validate_node_id`, `[0-9]+`, at `add_node`/`join_node` and on the id `join_node` mints; node URLs refuse whitespace and control characters), `crates/venus-graph/src/allocation.rs` and `project.rs` (`validate_workspace_id` — a hyphenated UUID or the documented test form `[a-z0-9]+` — at `ensure_wiki`, `wiki_layout`, `copy_pairs`, `set_graph_copies`, `serve`, `open_writer_with`; `starts_with` on the `search:{ws}:` prefix instead of `LIKE '{db_id}%'`), and `crates/venus-graph/src/main.rs` (`serve` uses `try_from_env`). Tests added: `live::e15_identifier_injection_is_refused` (before: the injected `REMOVE TABLE victim` executed and the call returned `Ok`; after: refused), `http::tests::request_refuses_header_injection_and_control_chars`, `config::tests::from_env_refuses_surreal_user_with_cr` (before: accepted) and `from_lookup_refuses_credentials_with_control_chars`, `allocation::tests::entry_points_refuse_invalid_workspace_id_before_connecting`, `guard::tests::quote_ident_refuses_delimiters_and_control_chars`, `store::tests::validate_node_id_is_digits_only`, `validate_node_url_refuses_control_characters`. Base unit tests (`M2-merge-1.log`: 120 + 25 + 6 + 120 + 14) and base live suites (`M2-merge-2.log`: whole `recover` 104/104, `live` 18/18, `query` 1/1, `layout_live` 61/61, `third_node` 2/2, `graph_copies` 4/4) passed. Not a gate here: `project_live` is red on the base since at least `00ee118b` (`M2-base-project-*.log`), a pre-existing condition recorded in the integration log. **Follow-up M2F (2026-12-19, commit `143837e6`).** One statement M2 did not cover: the snapshot recreate's `DEFINE USER … PASSWORD` quoted `REPL_IMPORT_PASS` by doubling `'`, not an escape in SurrealQL 2.x — a password with `'` was a parse error, and `\'; REMOVE DATABASE victim; --` ran the `REMOVE DATABASE` on a throwaway node (found by M18's agent). The password now goes through `link::string_literal`; test `recover.rs::a_snapshot_rebuilds_with_a_quoted_import_password` (before: the parse error; after: the rebuild lands and the import user signs in with that password); base `recover` 120/120, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 70/70 (`07-fixes/logs/M2F-merge-2.log`).

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (`namespace`, `database`, `node_id` text). Code: `guard::quote_ident` in [guard.rs](../../../../crates/surrealastic/src/guard.rs); `link::ensure` / `raw` / `query_json` / `script` in [link.rs](../../../../crates/surrealastic/src/link.rs); `http::Request::new` in [http.rs](../../../../crates/surrealastic/src/http.rs) (`surreal-ns: {namespace}\r\nsurreal-db: {database}` with the root Basic auth); `shard_database`, `ensure_wiki`, `wiki_layout` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs); `store::add_node`, `store::join_node` in [store.rs](../../../../crates/surrealastic/src/store.rs); `writer::built_database` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A workspace id from `VENUS_GRAPH_WORKSPACES` becomes the commit-set database name and, with `_{epoch}_{shard}`, every shard database name. A node id from `add_node` becomes part of every rebuilt database name (`{set}__{node}__f{fence}`).
2. `quote_ident` wraps a name that is not a bare identifier in `⟨…⟩`. That quoting has no escape for `⟩`, and the scripts are multi-statement, so a namespace of `search⟩; USE DB x; REMOVE TABLE victim; USE NS ⟨search` runs the `REMOVE TABLE` on the node and returns normally (E15); a workspace id of `a⟩; REMOVE DATABASE ⟨b` yields `DEFINE DATABASE ⟨a⟩; REMOVE DATABASE ⟨b_1_0⟩` on every node. The same applies to a node id inside `REMOVE DATABASE IF EXISTS ⟨…⟩` when a rebuild cleans old names.
3. `Request::new` puts `namespace` and `database` into headers unescaped: a name with CR/LF injects a header, or a body, into the export/import request. The same request carries the root Basic credentials, and a `SURREAL_USER` with a CR or LF injects a header line.
4. `wiki_layout` and `copy_pairs` count and list sets with `set_id LIKE '{db_id}%'`. `_` is a `LIKE` wildcard, and workspace ids contain `-` while tests contain `_`; a wiki's count can include another wiki's sets ([L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated)).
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

**Severity:** Medium. **Kind:** Security / hardening. **When:** Latent (no caller reaches the gaps today; every accepted statement is replayed onto every copy forever). **Status:** 🟢 Done (2026-12-13, commit `f4d7c5f7` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `f4d7c5f7`).** Changed `crates/surrealastic/src/body.rs` (`accept_sql` strips string literals, splits top-level statements at brace depth 0, allowlists statement head keywords, refuses `array::append(`, self-updates, `RETURN`, `SLEEP`, and `$session`/`$auth`/`$token`/`$scope`; `Body::statement` refuses `DEFINE`/`REMOVE`; `Body::define` / `accept_define_sql` require `DEFINE`/`REMOVE` and restrict `REMOVE` targets to `TABLE`/`INDEX`/`FIELD`/`EVENT`). Extended `crates/surrealastic/tests/pure.rs::body_rule` (failed before fix, passed after). Base unit tests (`logs/M3-merge-1.log`, `-1b`, `-1c`) and base live suites (`logs/M3-merge-2.log`, `-3.log`: `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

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

**Severity:** Medium. **Kind:** Security / poisoning. **When:** Live (needs a wrong `rids` from the owner or a manual edit of the commit set). **Status:** 🟢 Done (2026-12-13, commit `9bece147` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `9bece147`).** Changed `crates/surrealastic/src/layout.rs` (added `check_rid`/`check_rids` validating each rid via `Body::new().try_delete(rid)` and rejecting any `_`-prefixed table; wired into write path `push_item`/`commit_chunks`/`shard_body` and read-back path `item_from`/`ItemPages::next`). Added unit test `layout::tests::rids_must_be_valid_non_underscore_record_ids` (failed before fix, passed after). Base unit tests (`logs/M4-merge-1.log`, `-1b`) and base e2e sweep (`logs/M19-merge-2.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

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

**Severity:** Medium. **Kind:** Robustness. **When:** Live, rare (needs a server error whose text contains a guard word: an owner `THROW` or `ASSERT` message, or an engine message that echoes a value or record id — E3). **Status:** 🟢 Done (2026-12-12, commit `5d0b459a` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — guarded write](../scale.md#guarded-write) (replies `ok`, `already`, `fenced`, `gap at N`, `divergent`). Code: `guard::classify` in [guard.rs](../../../../crates/surrealastic/src/guard.rs), applied to every statement error in `link::parse_reply` / `link::apply` in [link.rs](../../../../crates/surrealastic/src/link.rs); `Writer::write` (`Reply::Fenced` → `stopped`) in [writer.rs](../../../../crates/surrealastic/src/writer.rs). The engine-error side of text classification is [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes).

**Actual (2026-12-12, commit `5d0b459a`).** `guard.rs`: the guard throws `__repl_fenced__`, `__repl_divergent__` and `__repl_gap__ <n>`; `classify` strips SurrealDB's optional `An error occurred:` prefix and matches the whole message, with the legacy words (`fenced`, `divergent`, `gap at <n>`) kept as exact-match fallbacks for one release of rolling upgrade; `FIRST_BODY_STATEMENT = 9` (`USE` + 4 `LET` + 4 `IF`) names where the body starts. `link.rs`: `classify_statement_error(index, text)` reads a guard reply only in an error raised before the first body statement — anything at or after it is the body's; `parse_reply` uses it; `apply_past_the_gate`'s `query.await` error arm no longer classifies at all (H1's `SendError::from` sorts that error). Tests added: `guard.rs` `classify_rejects_substrings_in_arbitrary_errors` (before: `left: Some(Fenced), right: None`), the marker and legacy-fallback tests; `link.rs` `classify_statement_error`'s index rule; `tests/live.rs` `body_error_with_guard_word_does_not_fence_writer` (E3a/b/c: a type error on the value `fenced` is the body refused; `writer.write(Body::statement("THROW \"fenced\""))` leaves the writer running and the copy `refused` — before: `ApplyReply { status: Fenced }`, then `Err("fenced")` with `is_stopped = true`, then every later write `Err("writer stopped")`). Commit `5d0b459a` (the merge of `f74a61c0`). After the merge: unit 79 + 24 + 6 + 11; because this changes how every guard reply is recognised, both live suites ran whole on the base — `live` 15 (86 s) and `recover` 94 (270 s), the real `fenced`, `gap`, `divergent`, `already` and takeover replies included. No stalls.

**Affects.** The whole writer (every set in the process), catch-up starts, copy rebuilds.

**Flow.**

1. The guard throws plain words: `THROW "fenced"`, `"divergent"`, `"gap at N"`. `classify` looks for those words anywhere in the error text of any statement of the script.
2. SurrealDB's type errors echo the value: a Venus body fails a field type check on a value that contains the word `fenced` (a document whose `level` field received the text `divergent` is the same case); `classify` reads it as the guard's reply (E3a: `ApplyReply { status: Fenced }`).
3. `Writer::write` sets `stopped`; the entry rolls back at the tip with `Err("fenced")`; every later write on every set fails "writer stopped" (E3b, E3c); the renew loop exits within 3 s and the lease lapses — and the process never re-opens its layouts ([H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)). For `divergent`: `Reply::Out`, `note_out`, the copy `failed`, a snapshot from the reference, which refuses the same body and is rebuilt in turn; the job is re-run each second ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)).
4. The body-result variant of this concern was **disproved**: with the guard script's shape SurrealDB returns only `NONE` and the transaction's `RETURN` objects, so a stored `status: ok` never reaches `parse_reply` (E2).

**Fix.**

1. Throw unguessable markers from the guard (`__repl_fenced__`, `__repl_gap__ {n}`, `__repl_divergent__`, or a `surrealastic:` prefix) and match the whole message. Keep the old words as a fallback for one release if a rolling upgrade needs it.
2. Classify only errors raised before the first body statement; anything else is `Body`.
3. **Test:** E3a as a regression: a type error on the value `fenced` returns `Err`, and `writer.write(Body::statement("THROW \"fenced\""))` leaves the writer running and the copy `refused`.

**Trade-offs.** None.

**Merges:** scale-audit M11; scale-audit-v2 M5.

---

## M6. Bad inputs panic instead of failing the job, and a repeating job error is retried every second forever

**Severity:** Medium. **Kind:** Robustness. **When:** Live (the endless retry); Latent for the panic (the fixture block ids are `h1` and `h2`; the extractor comes with the next board: a `HeadingBlock.block_id` with `-`, `.`, or a space; duplicate block ids). **Status:** 🟢 Done (2026-12-08, commit `d47b1e74` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [plan.md step 6](./plan.md#6-step-project) ("A failure that would repeat (`key collision`, an invalid doc id) marks the row `failed`"; "Graph not acked"). Code: `record_id`, `ident`, `Body::upsert`, `Body::delete_range` in [body.rs](../../../../crates/surrealastic/src/body.rs); `quoted_bare`, `heading_id`, `mention_id`, `plain_id`, `heading_blocks` in [project.rs](../../../../crates/venus-graph/src/project.rs); `claim_job`, `release_pending`, `repeats`, `run_job` in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs); the loop in [main.rs](../../../../crates/venus-graph/src/main.rs).

**Actual (2026-12-08, commit `d47b1e74`).** `body.rs`: checked builders `Body::try_upsert`/`try_delete`/`try_delete_range`/`try_insert_relation` return `record id …` / `table name …` errors; `Body::is_id_part` is the one alphabet decision (`[A-Za-z0-9_-]`), accepted by the record-id parser inside array keys; `record_id`/`ident` error instead of asserting (the infallible builders remain as wrappers for the callers that pass a constant id, about 35 sites in files this fix did not touch). `project.rs`: `heading_blocks` validates each block id like `doc_id` and reports a repeat as an error; `project` uses the checked builders; the `contains` edge is keyed `contains:[docId, blockId]`; `serve` runs `ensure_graph_jobs` once; `quoted_bare`'s assert is gone. `jobs.rs`: `MAX_ATTEMPTS = 10` — the tenth failure on an error `repeats` does not know marks the row `failed` with `last_error`; `repeats` also knows `block id` and `record id`; `claim_job` no longer runs DDL. Tests added: `crates/venus-graph/tests/project.rs` `bad_input_dash_block_id_is_accepted`, `bad_input_duplicate_block_ids_fail_the_job`, `bad_input_block_id_outside_the_alphabet_fails_the_job`; `crates/venus-graph/tests/enqueue.rs` `attempt_cap` (`fault`). Before the change: both bad ids panicked at `project.rs:490` (`record id part h-2`, `h.2`) leaving the row `pending` with `owner` set; the duplicate-id row was `("pending", None, 1, Some("heading block id h2 repeats"))`; the cap row was still `pending` after ten failures. One reading of the Fix recorded: its step 5 says the `h-2` document ends `failed`, but its step 2 makes `-` a valid block-id character, so that test asserts the job commits (heading and `contains` edge on the graph, heading on a shard copy); the `failed`-row assertions use duplicate ids and ids outside the alphabet. Commit `d47b1e74` (the merge of `a9bb2bbd`, rebased over M11's `claim_job`; the two units' tests share `tests/enqueue.rs`). After the merge: venus-graph lib 4, surrealastic lib 65 + `layout` 23 + `pure` 6 passed; the whole `enqueue` suite 6 passed (M11's and M6's tests together) and the three `project` tests passed on the base (`.review-work/scale-audit/07-fixes/logs/M6-merge-1.log`, `M6-merge-2.log`). No stalls.

**Affects.** Every workspace served by the process (the panic); the wiki's `graph_jobs` row and its later work (the retry).

**Flow.**

1. `Body::upsert(id)` calls `record_id`, which is an `assert!(is_record_id(id))`. `Body::delete_range` asserts on the table name. `quoted_bare` asserts that a record-id part is non-empty letters, digits, or `_` (an `assert!`, while `doc_id` gets the graceful "doc id must be" error).
2. The next board's extractor derives heading block ids from headings. A slug with a `-` (`# Getting-started` → `getting-started`) is the common case, and it is not accepted: a block id `h-2` panics at `quoted_bare` after the claim, and the row is left `pending` with `owner` set ([M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies)). `project` runs inside the `serve` loop (`run_job`); the `assert!` panics that task; `main` has no catch, so the process exits (E13). Every workspace served by that process loses its writer and its monitor until a supervisor restarts it, and the same document panics it again.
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

**Severity:** Medium. **Role:** Architect. **When:** Latent (a shard body the search schema rejects on every copy: a field type or `ASSERT` added by `define_on`, or a rid `type::record` cannot parse). **Status:** 🟢 Done (2026-12-14, commit `eca90388` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-14, commit `eca90388`).** Follows D6. Changed `crates/surrealastic/src/writer.rs` (`Writer::write` types its two every-copy-refused returns with `BodyRefused` as the error's root; `Display` stays the engine text), `crates/surrealastic/src/layout.rs` (`apply_group` parks a refused pack in a per-shard in-memory list `Parked { commit, key, reason }` — capped at 4096 per shard — sends the cursor alone so `_layout:cursor` passes the commit and later commits keep applying; the pump backs off `200 ms × 2^(n−1)` capped at 10 s per shard; a refill that meets a refused body retries the pack one item at a time, parks and skips what is still refused and records it; an item that lands drops its park), `crates/surrealastic/src/store.rs` (`repl_copy.reason` accepts `'parked'`; `set_copy_state` keeps a `parked` reason across a state change; `pool_health` counts parked copies), `crates/surrealastic/src/place.rs` (`parked_health`: a set with a parked copy reads yellow unless red), and `crates/surrealastic/src/link.rs` (`body_refusal`, the writer's own body-vs-rest classification for an error that has lost its variant; `SendError::from_db`/`from_api` take `&`). Tests added in `crates/surrealastic/tests/layout_live.rs`: `a_body_every_copy_refuses_is_parked_and_the_shard_moves_on` (before: `the pump re-sends the refused body every 200 ms: (2, 2) then (6, 6)`, `M7-regression-1.log`; after: sends stop, a later commit lands on both copies, the set reads yellow with reason `parked`), the refill variant, and the park-clears variant; unit tests for `parked_health`. Base unit tests (`M7-merge-1.log`: 122 + 25 + 6 + 122 + 14) and base live suites passed (`M7-merge-2.log`: `recover` 104/104, `live` 18/18; `M7-merge-3.log`: `query` 1/1, `layout_live` 64/64, `third_node` 2/2). One flake: `query::statement_stays` returned `behind` once in `M7-merge-2.log` (the same line as `sweep-2.log` on 2026-12-13, a tree without M7) and passed on the immediate re-run. The park list is in memory (the Postgres mark persists); no operator command lists or replays parks yet.

**Where:** [scale.md — refused body](../scale.md#refused-body) ("Every copy refusing the same body is not a refusal. The body is bad: the caller receives the error"). Code: `apply_group`, `apply_in_order`, `drain_queue` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); the pump task in `Layout::open`; `Writer::write`'s `every_copy_rejected` branch.

**Flow.**

1. Commit c (acked on the graph) carries an item whose shard body fails on both copies; `apply_group` returns `Err`; the commit is queued.
2. Every 200 ms pump tick re-sends the same failing entry to both copies; later commits queue behind it; the shard's cursor stops; `lag()` grows; `min_commit` reads answer `behind` forever.
3. After 24 h `_layout_commit` passes the age limit and the shard is refilled from `_layout_item`; the refill writes the same item body through `run_body`, fails the same way, and never completes.
4. The design's rule cannot hold for shards (the caller hears only commit-set failures), and no state marks the shard or the item.

**Fix.** Follows [D6](#d6-when-a-shard-body-is-refused-by-every-copy), taken.

1. In `apply_group`, classify an all-copies body rejection: park the commit in a per-shard dead-letter list, mark the set yellow with the reason in `repl_copy.reason`, and keep applying later commits. Back the pump off when it repeats.
2. The refill skips a parked item and records it.
3. **Test:** a shard schema with `DEFINE FIELD text ON heading TYPE string ASSERT $value != "x"` via `define_on`, then an item with text `"x"`; assert the pump stops re-sending within a few ticks and the condition is visible (today sends grow every 200 ms).

**Trade-offs.** See [D6](#d6-when-a-shard-body-is-refused-by-every-copy).

**Decision:** [D6](#d6-when-a-shard-body-is-refused-by-every-copy) taken.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) M3.

---

## M8. Repairs have no retry, `refused_again` is never repaired or replaced, and a rebuild stopped by `node is down` strands the copy `failed`

**Severity:** Medium. **Role:** Architect. **Kind:** Dead state. **When:** Live for the first part (any transient failure during a repair); Live for the `node is down` case (the open follow-up recorded in [plan.md step 13](./plan.md#13-step-graph-copies): a node paused long enough to be marked `down`, then unpaused); Latent for the dead state (a second refusal of the same entry after a rebuild). **Status:** 🟢 Done (2026-12-14, commit `ecd8f1fa` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-14, commit `ecd8f1fa`).** Changed `crates/surrealastic/src/writer.rs` (`spawn_repair` runs a repair once at once, then again after 1 s, doubling to 30 s, while the writer holds the lease — one loop per `(set, node)`, stopped by `writer.stopped()`, a survivor copy, or the copy leaving `refused`/`failed`; `Mover::on_body_error` hands a copy whose inline ladder failed to that loop; after a rebuild's `switch_copy_database` a `failed` copy is `lagging` in memory and Postgres before `finish`; `Mover::finish` writes `lagging` to Postgres when a `down` node moved a `failed` or `joining` copy there; `Writer::load_set` lists `failed{refused_again}` as `Inherited::RefusedAgain`, rebuilt once its version equals an in-sync copy's; `Writer::repair_divergent`, `Writer::repair_refused_again`), `crates/surrealastic/src/layout.rs` (`probe_set` re-triggers the repair of a `failed{divergent}` copy on a ready node that is not in backoff; `place_set` counts a `failed{refused_again}` copy as absent after `REPL_REALLOCATE_DELAY_MS`: a `joining` copy goes to the next ranked node and the failed copy is removed once that copy is `in_sync`, or the copy is rebuilt in place at most once per delay), and `crates/surrealastic/src/store.rs` (`REFUSED_AGAIN`). Tests added: `recover::a_failed_repair_is_retried` (before: the copy stays `refused` after `snapshot export: connect 127.0.0.1:28731: Connection refused`; after: `in_sync`), `recover::an_inherited_refused_again_copy_is_rebuilt_once_versions_match` (before: did not come back), `recover::an_inherited_refused_again_copy_on_another_version_is_left` (a guard), `layout_live::a_rebuild_stopped_by_node_down_leaves_the_copy_lagging` (before: the copy is `failed` with reason `divergent` after the switch), `layout_live::a_refused_again_copy_is_rebuilt_in_place_after_the_delay` and `a_refused_again_copy_is_replaced_on_the_next_node_after_the_delay` (before: timed out waiting). Base unit tests (`M8-merge-2.log`: 122 + 25 + 6 + 122 + 14) and base live suites (`M8-merge-3.log`: whole `recover` 107/107, `live` 18/18, `query` 1/1, `layout_live` 67/67, `third_node` 2/2, `graph_copies` 4/4) passed. Flakes on record: H15's wall-clock `commit_chunks_is_linear_on_4000_venus_shaped_items` failed twice under a load average of 147 and passed 3 of 3 in isolation (`M8-h15-1..3.log`); `graph_copies::quorum_wait` and `query::statement_stays` failed once each on the branch and passed on the re-run and on the base. The `refused_again` delay is this process's memory: a takeover restarts it.

**Where:** [scale.md — refused body](../scale.md#refused-body) step 4 ("The writer stops sending to it, and the monitor and placement handle it as a lost copy"), [scale.md — snapshot](../scale.md#snapshot) steps 5–6. Code: `Mover::on_body_error`, `note_out`, `repair`, `finish`, `spawn_repair`, `queue_repairs`, `Mover::start`, `fill_in_background`, `Mover::rebuild`, `LaneCopy::catch_up`, `LaneCopy::snapshot` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `probe_set`, `place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. **No retry.** Copy Y refuses a body twice → `refused` → `repair` → `rebuild`; the snapshot export or `commit_source` fails because the reference misses the 400 ms `PROBE_DIAL`, or the node is briefly unreachable; the error is printed and Y stays `refused`. `probe_set`, `start`, and `fill_in_background` skip it until a process restart.
2. **`node is down` after the switch.** Node 5 is paused long enough for the monitor to mark it `down`, then unpaused. Before the monitor's next probe writes `up`, a write or catch-up finds node 5 divergent, marks it `failed` (`reason = 'divergent'`), and spawns `Mover::rebuild`. `LaneCopy::catch_up` (with `rebuild: true`) runs `snapshot`, which does not check `job.down`: the export, import, and `switch_copy_database` succeed, so node 5 serves the rebuilt database at `L0`. The tail loop (`while applied < to`) then hits `node_is_down(&job.down, …)` and bails "node 5 is down".
   - Tail needed (`applied < to`): `finish` clears `catching` and, because the state is still `"failed"`, leaves node 5 `failed` in memory and Postgres. `probe_set` skips `failed` copies, so nothing retries until a writer restart or takeover.
   - No tail needed (`applied >= to`): `finish` sees `down == true`, sets `copy.state = "lagging"` in memory only, sets `revive = false`, and skips `store::set_copy_state`. Memory says `lagging` (so `probe_set` eventually catches it up and writes `in_sync` — why the test passed 3 of 3 times), while Postgres keeps `failed` until then.
   - Failed before the switch: if `snapshot` itself fails (node 5 briefly unreachable), `finish` also leaves the copy `failed` with nothing in the same writer to retry it.
3. **`refused_again`.** The claim's repair list matches only `failed{divergent}`, `failed{version}`, and `refused`; `place_set` sees an existing copy row on the wanted node and adds nothing. The copy is dead forever, although the design says placement handles it as lost (the monitor never writes copy state; placement never replaces a row that exists).

**Fix.**

1. Give repairs the backoff loop catch-up has (`fill_in_background`-style) while the writer holds the lease; stop on `writer.stopped()` or once the copy leaves `failed`.
2. Inside `LaneCopy::snapshot`, right after `switch_copy_database` succeeds (or in `Mover::rebuild` when a switch occurred), transition the copy from `failed` to `lagging` in memory and Postgres: the divergent database is gone, the copy is now merely behind and belongs to the probe's normal catch-up loop. In `finish`, when `down == true` moves a copy from `failed` or `joining` to `lagging`, write `lagging` to Postgres so the two agree.
3. Let `probe_set` re-trigger `rebuild` / `refill_shard` for `failed` copies whose reason is `divergent` when not in backoff.
4. In `place_set`, treat a `failed{refused_again}` copy as absent after `REPL_REALLOCATE_DELAY_MS`: place a `joining` copy on the next ranked node, or rebuild in place. Add `refused_again` to the claim's repair list once the copy's version matches an in-sync copy again.
5. **Test:** `RejectEntry` → `failed{refused_again}`; clear the fault; run probe and placement for `2 × REPL_REALLOCATE_DELAY_MS`; assert the copy leaves `failed`. `hold_state` on the reference during a repair, release it; assert the repair is retried. Pause B past `REPL_DOWN_MS`, mark it divergent, unpause before the monitor writes `up`; assert B ends `in_sync` in Postgres and memory without a restart.

**Trade-offs.** Retrying a `refused_again` copy costs repeated rebuilds on a node that may be broken; the delay bounds that to one attempt per interval. Retrying a pre-switch failed rebuild with backoff removes the last case where a transient transport hiccup during repair strands a copy until takeover.

**Merges:** scale-audit-skilled M4; graph-copies-review M4.

---

## M9. A catch-up refusal never enters the refused repair ladder

**Severity:** Medium. **Role:** Architect. **When:** Latent (a copy that missed the live write and deterministically rejects the replayed entry: schema drift while down, an engine difference mid rolling upgrade). **Status:** 🟢 Done (2026-12-15, commit `759932ea` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-15, commit `759932ea`).** Changed `crates/surrealastic/src/writer.rs` (`CopyRt.refused_replay` remembers, per copy, the lsn its last catch-up job was refused at; `Mover::finish`'s `Err` arm, when the job failed with `catch-up refused at lsn N` and the copy was already refused at that lsn, marks the copy `refused` in memory and `repl_copy` and hands it to `spawn_repair(Inherited::Refused)` — M8's repair loop, one per `(set, node)` — which runs the ladder: version, `ensure` and one resend, then a rebuild or refill; a first refusal, or one at another lsn, keeps today's path (`lagging` with the probe's backoff); the `Ok` arm forgets the lsn; `catch_up_refused` / `catch_up_lsn` / `CATCH_UP_REFUSED`, with the error text unchanged; `Writer::rejected_replays` is `pub` as a fault-only test hook). Tests added in `crates/surrealastic/tests/recover.rs`: `a_catch_up_refusal_is_refused_on_the_second_replay` (before: the copy stays `lagging`, replays the same entry again, `rejected_replays()` climbs and no repair starts, `M9-regression-1.log`; after: `refused` while the ladder's rebuild waits at `L0`, then `in_sync`, `rejected_replays()` stays 2) and the guard `a_one_off_catch_up_refusal_is_not_a_refusal` (one refused replay, then a good one: never `refused`). Base unit tests (`M9-merge-1.log`: 122 + 25 + 6 + 122 + 14) and base live suites passed (`M9-merge-2.log`: whole `recover` 109/109, `live` 18/18; `M9-merge-3.log`: `query` 1/1, `layout_live` 67/67, `third_node` 2/2, `graph_copies` 4/4). The first `query` run failed at `statement_stays` (`query.rs:879`), a timing race of the test that fails on the base without M9 too (interleaved A/B, `logs/ab-query-*.log`); it is closed by the harness unit QH.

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

**Severity:** Medium. **Role:** Architect. **When:** Latent (a commit copy that misses the 400 ms maintenance bound at open, a `wait_through` 10 s miss, or any `refill_one` error during open). **Status:** 🟢 Done (2026-12-15, commit `ec557f12` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-15, commit `ec557f12`).** Changed `crates/surrealastic/src/layout.rs` (`rebuild_queue` is best effort and returns `()`: every shard-side error it used to propagate — `load_set` of the commit set, `commit_source`, `wait_through`, `trimmed_behind`, `refill_trimmed`, `read_commits` — is logged and the shards it could not rebuild wait in `Inner.rebuild_waiting` with their last error; only the claim can fail `Layout::open`; `commit_source` at open repeats its pass — 400 ms to dial and 400 ms for the state read per in-sync copy at the head — every 50 ms for 10 s, the constant `wait_through` uses, while a refill, `refill_one` and `replay_tail` keep one pass; each 200 ms pump tick rebuilds the shards whose back-off ended, 1 s doubled per failure capped at 60 s, placing rebuilt commits before anything a live write queued meanwhile; `Layout::rebuild_waiting()` and the fault-only hook `Layout::hold_commit_source`). Tests added in `crates/surrealastic/tests/layout_live.rs`: `a_slow_commit_copy_does_not_fail_the_open` and `a_silent_commit_copy_leaves_the_queue_for_the_pump` (before: `Layout::open` returned `Err: no in-sync commit copy at the head answers`, `M10-regression-1.log`, `-2.log`; after: `Ok`, and the pump rebuilds once the copy answers). **H3's test `a_malformed_commit_item_fails_the_queue_rebuild` was rewritten to the new contract**: the open is `Ok`, the shard waits with `_layout_commit:N does not parse`, nothing is queued for it and every retry fails the same way — the body is still never replayed. Base unit tests (`M10-merge-1.log`: 122 + 25 + 6 + 122 + 14) and base live suites passed (`M10-merge-2.log`: whole `recover` 109/109, `live` 18/18, `query` 1/1, `layout_live` 69/69, `third_node` 2/2; `graph_copies` 4/4 four times on the same commit, `QP-e2e-1..4.log`). The first whole `graph_copies` run (`M10-merge-2.log`) failed once in H9's `quorum_wait` (`the pending write never returned`), a rare failure of the quorum path since M8 that did not reproduce in eight further runs — see the finding in the integration log.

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

## M11. A `graph_jobs` row is stranded when its claimant dies

**Severity:** Medium. **Role:** Architect. **When:** Live (`serve` or a job runner killed or panicked between `claim_job` and `record_sha` / `release_pending` / `mark_failed`). **Status:** 🟢 Done (2026-12-08, commit `2936bf06` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [step 7](./plan.md#7-step-enqueue) ("One writer claims the row") and [step 6, Graph not acked](./plan.md#6-step-project) (only a clean failure releases the claim). Code: `claim_job` (`state = 'pending' AND (g.owner IS NULL OR g.owner = $2)`) in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs); the sidecar's `enqueue_graph_job` keeps `owner` for a pending row in [queue.rs](../../../../crates/venus-sidecar/src/queue.rs); `holder_name` gives every process start a new name.

**Actual (2026-12-08, commit `2936bf06`).** `jobs.rs` `claim_job`: the `picked` CTE also takes a pending row whose `owner` holds no valid lease under `writer:{ws}` (`NOT EXISTS (SELECT 1 FROM repl_lease l WHERE l.name = $1 AND l.holder = g.owner AND l.lease_until > now())`); the claim still requires this holder's valid lease and writes this holder's name and the lease's fence; no knob, no migration, the sidecar untouched. One tightening over the review's snippet: the predicate names `writer:{ws}` (`l.name = $1`), because a `serve` process holds one writer lease per workspace plus `monitor` under one name and the any-lease form kept the row stranded while its holder had lost `writer:{ws}` (a probe run with the literal form fails the new test at that step, `.review-work/scale-audit/07-fixes/logs/M11-e2e-3.log`). Test added: `crates/venus-graph/tests/enqueue.rs` `dead_claimant_row_is_reclaimed` — before the change: `panicked at crates/venus-graph/tests/enqueue.rs:249: E7: the new holder reclaims the row of a dead claimant` (`claim_job(…, "holder-b")` was `None` after the lease moved and a flush coalesced into the row; the row `pending`, `owner = holder-a`); after: ok. Commit `2936bf06` (the merge of `9f5158e8`). After the merge: venus-graph lib 2 passed; the `enqueue` suite 5 passed on the base (`.review-work/scale-audit/07-fixes/logs/M11-merge-1.log`, `M11-merge-2.log`). No stalls.

**Affects.** The wiki's `graph_jobs` row: projection stops updating for that wiki.

**Flow.**

1. `claim_job` sets `owner = H1`. The process dies.
2. The restarted process has a new holder name: `claim_job` returns `None` every second and nothing is logged (E7: after the lease moved, `None`; after a flush, `None`; row `pending`, owner `holder-a`).
3. The sidecar's next flush coalesces into the pending row and keeps `owner`. Only `lost` → `requeue` or manual SQL clears it. [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)'s panic reaches this on every restart with a fixed `VENUS_GRAPH_HOLDER`.

**Fix.** Reclaim a stale claim in the same CTE: `(g.owner IS NULL OR g.owner = $2 OR NOT EXISTS (SELECT 1 FROM repl_lease l WHERE l.holder = g.owner AND l.lease_until > now()))`, or age on `claimed_at`. **Test:** E7 as a regression (Postgres-only): claim as A, move the lease to B, `claim_job(…, B)` returns `Some`.

**Trade-offs.** None; the lease row is already the authority in the claim.

**Source:** [scale-audit-v2](./scale-audit-v2.md) M4.

---

## M12. The shard backlog is unbounded in memory, loaded whole at takeover, and drained inline on the write path

**Severity:** Medium. **Kind:** Performance / Memory. **When:** Live (the in-memory queue during a search outage; the drain after any shard outage; `trimmed_behind` on every drain once the commit set was ever trimmed); Latent (a shard far behind: a long outage, an epoch flip, or a trimmed commit set; a backlog of 10 000 queued commits). **Status:** 🟡 In progress (since 2026-12-21, implement-fixes, branch `fix/scale-audit-M12`). [Back to summary](#issues)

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

## M13. The guarded-write reply echoes every row, and every entry is validated, serialised, and echoed several times per send

**Severity:** Medium. **Role:** Performance. **When:** Live. **Status:** 🟢 Done (2026-12-20, commit `e736a7da` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `e736a7da`).** Functions: `body.rs` — `Body` gains three per-body caches (`OnceLock`: the rendered statements, the digest, the body rule's verdict), reset by `invalidate()` at the top of every builder method that changes statements or parameters (`try_upsert`, `try_delete`, `try_delete_range`, `try_insert_relation`, `statement`, `define`, `append`, `bind`/`bind_value`); new `sql_text()`, `digest_text()`, `check()` (`accept_sql` once per body, the verdict cached) and `statements_value()`; `try_upsert` and `try_insert_relation` end their statement with `RETURN NONE`; `statement()` appends the clause when the text's last top-level statement is an `UPSERT`/`UPDATE`/`RELATE`/`INSERT`/`CREATE` without a `RETURN`/`TIMEOUT`/`PARALLEL` word of its own; `DELETE`s keep their text (2.7.0 answers `[]` to a delete by default); a fault-only thread-local `RULE_RUNS` counter. `link.rs` — `run_body` reads the cached verdict and text; `apply_past_the_gate` binds `logstmts` (`statements_value()`) and `digest_text()` instead of `logbody` (a deep copy of every parameter) and `digest()`; `parse_reply` skips `Value::None` and `Value::Array` results before formatting; `status_word` finds `status` case-sensitively (the word compared with `eq_ignore_ascii_case` on a bounded prefix); `query_json_with` tests `None` before formatting (the rest is L12's). `guard.rs` — `script()`: the log row's `body: { statements: $logstmts, params: { p0: $p0, … } }` is built on the server from the parameters the body's statements already bind, so each parameter crosses the wire once; a parameter name that is not an identifier, or is one of the guard's bound names (`lsn`, `prev`, `prev_fence`, `fence`, `wfence`, `tag`, `at`, `logstmts`, `digest`), fails the send (`SendError::Body`); the guard's own `UPSERT _repl_log` and `UPDATE _repl:state` end with `RETURN NONE`. `writer.rs` — `Writer::write` calls `body.check()` once per entry. `cluster.rs` — fault-only accessors `reply_text_bytes()`, `reply_results()`, `accept_sql_calls()`. Tests added: `body.rs::a_builder_write_ends_with_return_none` — before the change: `UPSERT row:a CONTENT $p0;` did not end with `RETURN NONE;` (`07-fixes/logs/M13-regression-1.log`); `body.rs::the_rule_and_the_digest_are_built_once_per_body` (fault), `guard.rs::the_log_row_body_is_derived_on_the_server`, `link.rs::the_status_word_is_read_from_the_guard_reply` — new with the change; `recover.rs::a_guarded_write_reply_does_not_echo_the_body` (live) — before (`M13-e2e-3.log`, the send running the rule as on the base): `assert_eq!(runs, 1)` failed, `the body rule ran 3 times` (left 3, right 1); after (`M13-e2e-2.log`): ok — 108 bytes of reply in 4 results for a 512 KiB body to two copies, the rule once, the log row's statements, parameters and digest read back equal to the body's, the same body without the clause 54 bytes in 2 results. **Measured** (Apple M4 Max, 16 cores, 64 GiB; rustc and cargo 1.98.1; `surrealdb/surrealdb:v2.7.0` on Docker 29.10.1; 2026-12-19; every command through `e2e.sh` in the slot, the test's own prints are the numbers): the body rule (`accept_sql`) runs per entry for one 512 KiB body on two copies, ack 2 — before **3** (once at `write`, once per copy's send), after **1** (`M13-e2e-3.log` before, `M13-e2e-2.log` and `M13-e2e-11.log` after); the reply of one guarded write per copy, as the text of every result `parse_reply` is handed — **54 bytes in 2 results** with the builder's `RETURN NONE` and **54 bytes in 2 results** without it (108 bytes in 4 results for the two copies); outside a transaction (HTTP `/sql`, the shape `run_body` sends, `M13-scratch-2.log`) `UPSERT row:1 CONTENT { n: 1 }` answers `[{ id: row:1, n: 1 }]`, 25 bytes, and `[]`, 2 bytes, with the clause; `RELATE row:1->edge:1->row:2 CONTENT { k: 'v' }` 59 bytes → 2 bytes; the guard-shaped transaction with 8 writes of 32 KiB, the log row and the state row (`M13-scratch-4.log`) — 141 bytes (2 results) without the clause, 142 bytes with it; `DELETE edge:2` answers `[]`, 2 bytes, either way. **So the issue's Flow 1–4 (10 MB of reply and 30 MB of string churn per copy per write) does not occur on the compose image's 2.7.0 for the guarded write:** inside `BEGIN TRANSACTION … COMMIT TRANSACTION` SurrealDB reports the transaction's value alone, whatever the body; the clause is kept because it is the taken fix, costs nothing, and does remove the rows from the reply of a body that runs outside the transaction (`run_body`: a refill's, a replay's). The saving on the request side stands: the rule runs once, the rendered text and the digest are built once, and each parameter is bound once instead of twice. Commit `b57b2889` (rebased over M22, clean; `ad9255ad` before the rebase), merged `e736a7da`. After the merge on the base: unit 136 + 25 + 6, 137 (fault), 16 venus-graph (`M13-merge-1.log`); whole `recover` 123/123, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 71/71, `enqueue` 8/8, `third_node` 2/2, `compose` 3/3 in one pass, 1172 s (`M13-merge-2.log`). No stalls (one timing test, `claim_on_large_history_checks_tip_first`, failed once on the branch under a concurrent build at 303 ms against 300 ms and passed filtered at 288 ms, `M13-e2e-4.log` / `-5.log`). Not measured: the wire bytes of the request (no counter exists for the client's serialised message; the saving follows from the code: `logbody` is gone). Findings kept for the record: a body parameter named like one of the guard's bound variables would overwrite it (now refused at the send; a rule in `accept_sql` — "a parameter is `p<n>`" — would be the stronger form); `link::query_json_last` keeps its `to_string() == "NONE"` check (the same one-line change applies); `FIRST_BODY_STATEMENT`'s index arithmetic assumes one result per statement, so on 2.7.0 a body error's index never reaches the body's range and the classification falls through to `SendError::from(err)`, a body error, as M5 intends. The document lines (scale.md's write path, log row and reply; the surrealastic README) are for the last wave.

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

## M14. Reads after a database switch fail as statement errors instead of failing over

**Severity:** Medium. **Role:** Architect. **When:** Latent (a read that picks the switched copy during the map-reload window: tens of ms normally, up to `REPL_MAP_RELOAD_MS` while the listener reconnects). **Status:** 🟢 Done (2026-12-21, commit `bc61e826` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-21, commit `bc61e826`).** Functions: `router.rs::fail_kind_error` — the `SendError::Body` arm returns `Link` for `database_missing(&lower)` after its `behind` check and before `Statement` (this arm is where the router meets the engine's per-statement reply; `signin_refused` first, M18, kept); `router.rs::is_link` — `|| database_missing(lower)`, so `fail_kind` classifies the sentence as `Link` on the fallback path too; `router.rs::database_missing` (new) — the whole sentence `the database '<name>' does not exist` and nothing else (a missing table, also under the "There was a problem with the database: " prefix, or a database login stays the statement's error — ejecting a healthy copy for it would be wrong). `read_set` not touched: the Link path already ejects the copy (`finish_err` → `eject` 5 s + `drop_node`) and fails over to the second copy. `writer.rs::drop_previous_later` (new): a task that sleeps one `map_reload` interval, then takes the copy's rebuild lock, re-reads the copy — skipping when it serves the same name again (a third rebuild serving the name the second left) and logging on a Postgres error — and removes the previous database through a maintenance socket; nothing held during the wait. Called from `layout.rs::Inner::switch_built` (the refill's switch) and `writer.rs::LaneCopy::snapshot` (the catch-up snapshot's switch) instead of the immediate drop; the snapshot no longer fails on a failed drop (best effort, as `switch_built` already was). The delay covers exactly the two previous-database drops; the new database of a failed or fenced build, the `REMOVE DATABASE IF EXISTS` before a build, `sweep_built` and `remove_database` stay synchronous. No knob, no hook: the interval is `map_reload` (`REPL_MAP_RELOAD_MS`, default 30 000 ms). Tests added: `router.rs::tests::a_missing_database_is_a_link_failure` — before (the matcher neutralised by one temporary edit): `left: Statement, right: Link` (`07-fixes/logs/M14-regression-1.log`); after: ok; the text is SurrealDB 2.7.0's, taken from a live strict-mode probe (`M14-probe-1.log`), with the texts that must stay `Statement` beside it. `venus-graph/tests/query.rs::a_read_over_a_switched_copy_fails_over` (fault-only, called at the end of `query_live`; its own workspace and cluster with `map_reload` 3 s and `Speculative::Failover`, `router.reload()` then `freeze_map(true)` before the refill so the map names the previous database for good, `refill_copy_now` the awaited switch, node 1 pinned busy so node 2 is every read's first choice) — before, on the base's source: `query.rs:1559: M14: the read met the switched copy through the frozen map and answered: []` (`M14-e2e-5.log`); after: ok (`M14-e2e-3.log`, `M14-e2e-4.log`). Adapted, outside the list and stated: `layout_live.rs::two_rebuilds_of_one_copy_take_turns` (its last assertion read the immediate drop). Commit `623becb7` (rebased cleanly over L3, L12 and M21F → `597e043b`), merged `bc61e826`. After the merge on the base: unit 139 + 25 + 6, 144 (fault), 19 venus-graph (`M14-merge-1.log`); whole `recover` 127/127, `live` 18/18, `query` 1/1 (its step inside), `graph_copies` 5/5, `layout_live` 71/71, `third_node` 2/2 in one pass, 1142 s (`M14-merge-2.log`). No stalls; the agent never sent its completion report though its artifact was complete, and was asked to end. **Finding:** the nodes of `docker-compose.yml` start without `--strict`, so in the engine's default mode `USE` does not check the database and the statement runs on an empty database — a read of the dropped database answers `[]` (an unguarded read) or `behind` (a guarded one, which fails over); the `does not exist` sentence is the strict mode's. So Fix 1 is pinned by the unit test on the exact probed text and is live only under `--strict`; it is the delayed drop (Fix 2) that covers the map-reload window in default mode. Recorded, not done: whether production nodes run `--strict` was not checked beyond the compose file; a router that sees a missing database in default mode too is a follow-up (`--strict` on the nodes, or a `_repl:state`-exists check in the router's read script); the residual window is one `map_reload` at most (a router whose map is stale longer still answers `[]` for an unguarded read — pinned in the test's last phase); `sweep_built` at a build under a newer fence within the interval removes the old name early; a `#[tokio::test]` runtime dropped before the interval cancels the task (in production a process that exits within 30 s of a rebuild leaves the previous database to the next build's sweep). The document lines (scale.md's read path — the classification and the default-mode `[]`; the rebuild — the delayed removal) are for the last wave.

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

## M15. Every write costs every shard a transaction, cursor-only for shards without items

**Severity:** Medium. **Role:** Performance. **When:** Latent (`shard_count ≥ 8`; 64 shards means 128 transactions and 128 log rows per write, twice during a split). **Status:** 🔴 Open. [Back to summary](#issues)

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

## M16. The snapshot transport trusts its temp file, a truncated transfer, and an unbounded peer

**Severity:** Medium. **Kind:** Scale / Security. **When:** Live (the temp file); Latent for the rest (a shared host for the temp file; the source node or a proxy closing the TCP connection mid-export; a truncated transfer under TLS; a black-holed or trickling source). **Status:** 🟢 Done (2026-12-21, commit `960fcb31` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-21, commit `960fcb31`).** Functions (`crates/surrealastic/src/http.rs` unless named): requests are `HTTP/1.1` with `Connection: close` (one per connection); a probe on 2.7.0 (`M16-probe-1.log`) showed `GET /export` is close-delimited with no `Content-Length` under HTTP/1.0 and `transfer-encoding: chunked` under HTTP/1.1, with no SurrealQL end marker in the body — so the sentinel is HTTP's own terminator: the new `Framing { Chunked, Length(u64), CloseDelimited }` (`Framing::of(head)`) and `FramedReader` (the chunk state machine) refuse a body that ends before the zero-length chunk or before `Content-Length` (`truncated response: …`), under TCP and TLS alike; the per-table count of Fix 2 was not taken (not sound before the switch: the export is not a snapshot; the after-catch-up comparison already exists as `verify_rows`). E10: `read_import_response` — an answer the connection ends before `]`, or a zero-byte answer, is a failure; `[]` (the node's answer to an empty dump) is not. `Dump { dir, file }`: a `create_new` (O_EXCL) file of mode 0600 named `dump.surql` inside a fresh mode-0700 `tempfile` directory (prefix `surrealastic-`) under `REPL_SPOOL_DIR` or the temp dir, kept with `keep()`, removed on drop; the import validates and sends from the export's own handle with `Content-Length: <size>`; `dump_path`, `DUMP_N`, the `File::create` and the path-based re-open are gone. Bounds: `connect_within` (10 s, `TcpStream::connect_timeout`) and a per-request deadline `REPL_SNAPSHOT_DEADLINE_MS` (default 30 min, floor 1; `config.rs`) enforced by `Timed`, which sets the socket timeouts to `min(IO_TIMEOUT, time left)` and reports a timeout at the deadline as "the request's deadline passed". `tempfile = "3"` became a `[dependencies]` entry of surrealastic (it was never its dev-dependency). Touches outside the list, stated and accepted: `cluster.rs` one `Fault::TruncateExport` (the live test's hook), `writer.rs` its arm in `send`'s exhaustive match and `snapshot`'s `export_truncated(.., 32)` call, `tests/layout.rs` two clauses of a source-text contract that encoded the path-based send, `Cargo.lock`. Tests added: `http::tests::export_fails_when_the_source_ends_mid_body` — before: `Ok(Dump { path: "/…/surrealastic-{pid}-5.surql" })`; `export_fails_on_a_short_content_length_body` — before: `Ok(Dump)`; `import_failed_is_true_for_a_truncated_array` (E10) — before: `import_failed("")` was `false`; `import_fails_when_the_answer_ends_mid_body` — before: `Ok(())`; `a_tls_node_that_dies_mid_body_fails_the_export_and_the_import` (E18, built with a local TLS listener, not declared blocked) — before: `Ok(Dump)`; `the_dump_is_private_to_this_process` — before: "two dumps share a directory"; `export_stops_at_the_snapshot_deadline_against_a_trickling_source` — before: `Ok(Dump)` after the 3 s trickle; all after: ok (`07-fixes/logs/M16-regression-4.log` before, 7 of 8 failed; `-8.log` after, 8 passed). Live: `recover.rs::a_truncated_export_fails_the_rebuild` (the `TruncateExport` hook) — before, with the old client reproduced through two temporary lines: `the copy was switched in from a truncated export` (`left: "recover_2110f2__n28732__f1"`, `right: "recover_2110f2"`, no error line; `M16-e2e-2.log`); after: ok (`M16-e2e-3.log`). Commit `fa0f52cf` → amended by the orchestrator with the file's `#[allow(clippy::await_holding_lock)]` on the new test (its two kit-lock lines were the one new clippy warning; `6cbe957c`). After the merge on the base: unit 146 + 25 + 6, 151 (fault), 19 venus-graph (`M16-merge-1.log`); whole `recover` 128/128, `live` 18/18, `query` 1/1, `graph_copies` 5/5, `layout_live` 71/71 in one pass, 2111 s (`M16-merge-2.log`). No stalls of its own (its whole `live` sat 8 minutes in the `tls` test's readiness loop because `docker exec` took 15 s per call on the daemon — environmental, `99-integration.md` Stalls). Not done, recorded: no free-space check on the spool directory (an ENOSPC on the write; the write is bounded by M19's `REPL_MAX_DUMP_BYTES`, 4 GiB by default); the connect timeout has no black-hole unit test (this machine's local proxy accepts every connect); a proxy that downgrades to HTTP/1.0 close-delimited is still read as today (the transport talks to the node directly). The document lines (scale.md's snapshot steps 2–3 and bounds: HTTP/1.1 chunked, the terminator rule, the private dump, the three timeouts; the README rows for `REPL_SNAPSHOT_DEADLINE_MS` and `REPL_SPOOL_DIR`; any "HTTP/1.0" wording) are for the last wave.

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

## M17. Reader inputs have no size limits

**Severity:** Medium. **Kind:** Security / DoS. **When:** Latent (needs a caller that forwards user text; the API is library-only today). **Status:** 🟢 Done (2026-12-11, commit `5cb86d89` on `sg-search-cluster`). [Back to summary](#issues)

**Where:** [scale.md — read path](../scale.md#read-path). Code: `search`, `search_sql`, `exact`, `hydrate`, and `literal` in [query.rs](../../../../crates/venus-graph/src/query.rs); `guarded` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Actual (2026-12-11, commit `5cb86d89`).** `query.rs`: `search_sql(words, k, offset)` refuses `k > 100` (`k must be at most 100`) and `offset > 1000` (`offset must be at most 1000`) before it builds `LIMIT k + offset`; `literal`, through which both `words` and `exact`'s `norm` pass, refuses a text over 512 bytes (`search text must be at most 512 bytes`) before its quote scan; `page` and `hydrate_sql` are extracted so the hydrate batch is provably the page after `skip(offset).take(k)` — at most 100 ids. `project.rs`: `check_doc_id`, extracted from `project`'s loop beside M6's block-id check, refuses a `doc_id` over 256 bytes (`doc id must be at most 256 bytes`); the phrase is one `jobs::repeats` matches, so a too-long id marks the row `failed` instead of being re-queued. Length is checked before content everywhere; `router::guarded` and `jobs.rs` needed no change; the caps are private constants, not knobs. Caller survey: every test passes `k = 10`, `offset = 0`; the longest word 13 bytes, `norm` 36 bytes, test doc ids 7 bytes; production ids are UUIDs; the sidecar does not call `search`/`exact`. Tests added: in-module `query.rs` `k_is_capped`, `offset_is_capped`, `limit_is_the_page`, `text_is_capped`, `hydrate_batch_is_the_page`; `project.rs` `doc_id_is_capped`. Before the change the four cap tests returned `Ok` (`M17-regression-1`: 2 passed, 4 failed); after: 6 of 6 (`M17-regression-2`); unit 10 passed. Commit `5cb86d89` (the merge of `138bdfd9`). After the merge: venus-graph lib 10 passed; the `query` suite passed whole on the base (64 s; `logs/M17-merge-2.log`). **The `project` suite was not run**: it hangs on the base since C1's merge (`project_live` pauses the graph node and asserts the old failure; reproduced without this change, `logs/M17/stall-1/base-project_live.log`) — open, see `99-integration.md`.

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

## M18. Every connection signs in as SurrealDB root, and reads are not proved read-only

**Severity:** Medium. **Kind:** Security. **When:** Live. **Status:** 🟢 Done (2026-12-19, commit `9a0c4bdf` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `9a0c4bdf`).** Functions: `Config.surreal_reader_user` / `surreal_reader_pass` (`config.rs`; `SURREAL_READER_USER` / `SURREAL_READER_PASS`, defaults `venus_reader` / `venus_reader`, the root pair's lookup and control-character rules); `link::ensure` defines the reader on every namespace with `DEFINE USER IF NOT EXISTS … ON NAMESPACE … ROLES VIEWER` (name through `quote_ident`, password through the new `string_literal`); `link::Signin` (Root | Reader), `dial_as`, `dial_conn_as`, `cached_reader` — the writer's live, maintenance and snapshot sockets keep the root sign-in; `Cluster::read_conn` read-only pools per node and namespace (`cluster.rs`); `Router::read_set` runs `accept_read` before anything is dialed and reads on `read_conn`, a refused sign-in is a statement error (`router.rs`); the monitor's probe dials with `cached_reader`, a refused sign-in counts as alive (`monitor.rs`); `accept_read` (`layout.rs`, `pub(crate)`) refuses `UPDATE`, `DELETE`, `CREATE`, `INSERT`, `UPSERT`, `RELATE`, `DEFINE`, `REMOVE`, `LET`, `SLEEP` anywhere outside string literals and quoted identifiers, naming the keyword. Tests added: `layout.rs::tests::a_read_refuses_a_write_anywhere` — before: `accept_read("SELECT * FROM (UPDATE row SET n = 1 RETURN AFTER)")` was `Ok(())` (`07-fixes/logs/M18-regression-3.log`); `query.rs::a_router_read_that_writes_is_refused` — before: `Refused write: the router sent a write`, the router executed the bare `UPDATE` as root and every heading took the text (`M18-regression-4.log`); `the_reader_sign_in_cannot_write` — before: `There was a problem with authentication`, no read-only user existed (`M18-regression-5.log`); `the_router_signs_in_as_the_reader` (added with the change); `hedge_error_keeps_primary` and `cancel_releases` reworked (no `SLEEP` through the router by design); `live.rs::thrown_link_words_do_not_eject_node` uses a failing `SELECT` instead of `THROW`. Commit `c6e30575` (rebased over L9: `query.rs` keeps M18's doc comment above L9's `#[cfg(feature = "fault")]`), merged `9a0c4bdf`. After the merge on the base: unit 127 + 25 + 6, 127 (fault), 16 venus-graph (`M18-merge-1.log`); whole `recover` 117/117, `live` 18/18 (`M18-merge-2.log`), `query` 1/1, `layout_live` 70/70, `graph_copies` 4/4, `third_node` 2/2, `compose` 3/3 (`M18-merge-4.log`; the first chain's `query` step was the orchestrator's command without `--features fault`, which the suite needs since L9); `monitor_live` (`M18-merge-3.log`) red at its baseline line `monitor.rs:229`, the base's own `down_for` race. No stalls; three gateway/network drops resumed with the agent's context. Not done, recorded: the reader is defined `IF NOT EXISTS`, so a changed `SURREAL_READER_PASS` needs `REMOVE USER` per node first (`OVERWRITE` conflicted under two overlapping ensures); on SurrealDB 2.7.0 `Viewer` is read-only by the tables' `PERMISSIONS` (all default `NONE`), so a future `PERMISSIONS FULL` table would be writable through a reader socket — `accept_read` is the line in front of it; docker-compose.yml unchanged (no `venus-graph` service). **Found, for follow-up unit M2F:** `REPL_IMPORT_PASS` is quoted by doubling `'` at `writer.rs` ~7667, not an escape in SurrealQL 2.x — an injection demonstrated on a throwaway node. The document lines (README env table, scale.md — protocol, roles, defaults) are for the last wave.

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

## M19. The HTTP client reads responses whole and has no response size cap

**Severity:** Medium. **Kind:** Security / OOM. **When:** Latent (a misbehaving or compromised node). **Status:** 🟢 Done (2026-12-13, commit `99fa8268` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `99fa8268`).** Changed `crates/surrealastic/src/config.rs` (`REPL_MAX_DUMP_BYTES`, default 4 GiB) and `crates/surrealastic/src/http.rs` (capped non-dump HTTP response bodies at 8 MiB `RESPONSE_MAX` and `recv_dump` at `config.max_dump_bytes` via `copy_capped`; streamed `/import` responses incrementally via `send_import`/`read_import_response`; parsed bracketed IPv6 authorities in `parse_endpoint` via `SocketAddr`). Added unit tests `http::tests::version_refuses_body_past_response_cap` and `http::tests::request_parses_bracketed_ipv6_authority` (both failed before fix, passed after). Base unit tests (`logs/M19-merge-1.log`, `-1b`) and base e2e sweep (`logs/M19-merge-2.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

**Where:** Code: `Request::send`, `Request::exchange`, `read_head`, `Request::new`, `import` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. `send` copies the whole response body into a `Vec<u8>` with no cap: the `/import` response (one status line per statement of the dump, so millions for a large database) and `/version`. `import` then buffers it three times (`Vec<u8>`, `String`, `Value`).
2. `recv_dump` streams to disk with no cap ([M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)).
3. `Request::new` splits the authority on the last `:`. An IPv6 literal (`[::1]:8000`) keeps its brackets, which `TcpStream::connect((&str, port))` does not resolve, and `ServerName::try_from` rejects; TLS and HTTP paths fail on such a URL while the WebSocket path may not.
4. The Basic credentials go into the header unescaped; a `SURREAL_USER` with a CR or LF injects a header line ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)).

**Fix.**

1. Cap a response body at a few MB and the dump at `REPL_MAX_DUMP_BYTES`; fail past them. Stream the import response line by line instead of buffering it three times.
2. Parse the authority with `SocketAddr` for bracketed IPv6, else host and port.
3. **Test:** a fake node that answers `/version` with a 100 MB body is refused past the cap; `Request::new("https://[::1]:8000")` resolves.

**Trade-offs.** None.

**Merges:** scale-audit M12; scale-audit-v2 L8 (the `import` bullet).

---

## M20. Unwanted `joining` rows are never garbage-collected

**Severity:** Medium (lowered from High on revalidation). **When:** Live. **Status:** 🟢 Done (2026-12-15, commit `d9fb9476` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-15, commit `d9fb9476`).** Changed `crates/surrealastic/src/layout.rs` (`Inner::place_set` removes two kinds of copy before its `if !ready` gate: a `removed` node's `joining`, `lagging` or `failed` copies, right after `load_copies` and before M8's `absent` count, so no replacement is placed for a node that is gone; and any `joining` copy that is not in `wanted`, once `wanted` is final. A `removed` node's `in_sync` copy still waits for `ready`, as it may be a fill's only source. Each loop stops at the first `false` and only what it removed leaves `copies`; `Inner::remove_copy_and_databases` is the per-copy removal extracted verbatim from the post-gate loop. `probe_set` is unchanged.) Test added in `crates/surrealastic/tests/layout_live.rs`: `an_aborted_joining_copy_is_removed` (three search nodes, `HoldSend` and `hold_probe` create the stuck case; before: `timed out waiting for the stray joining copy on n28731 is removed`; after: the stray goes while its home is still `lagging`, and a removed home's `lagging` row goes while the spare is still `joining`). Base unit tests (`M20-merge-1.log`: 122 + 25 + 6 + 122 + 14) and base live suites passed (`M20-merge-2.log`: whole `recover` 109/109, `live` 18/18, `query` 1/1, `layout_live` 70/70, `third_node` 2/2; `graph_copies` 4/4 three times on the same commit, `M20-merge-3.log`). The first whole `graph_copies` run failed once in C2's `a_silent_survivor_is_quarantined` (`fenced` on a fresh claim while the monitor was still settling the previous scenario's nodes) — a lease choreography race of the suite at a line this change cannot reach; recorded in the integration log with H9's `quorum_wait` finding. A `removed` node's `lagging` copy now goes before `ready` even when it is the set's only data-holding copy — step 2 of the Fix as written; reachable only by `remove_node` on that node, and noted for the report.

**Revalidation note.** In the common case the stray row is temporary. When the old home comes back `lagging`, it reaches `in_sync`, `ready` turns true, and the removal loop deletes the unwanted `joining` copy. The row stays only while a wanted, non-replaced copy is stuck `failed` or `refused`. Until then the cost is wasted catch-up work, with no lost redundancy.

**Where:** `Layout::place_set` and `Layout::probe_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. Node 1 goes `down` past `reallocate_delay`. `place_set` inserts a `joining` copy on replacement node 3.
2. Before node 3 finishes catching up and becoming `in_sync`:
   - Either node 3 is marked `draining` / `removed`, or node 1 comes back `up` (still `lagging`), or a fourth node joins and takes node 3's spot in `wanted`.
3. Node 3 is no longer in `wanted`, and its row is still `state = 'joining'`.
4. `place_set` checks `ready` (every wanted non-replaced node must be `in_sync`). While node 1 is still catching up (or the new replacement is `joining`), `ready` is `false`, so `place_set` returns early without touching node 3's stray `joining` row.
5. Even worse, if `wanted` has a node that is `failed` or cannot reach `in_sync`, `ready` stays `false` indefinitely. Meanwhile `probe_set` sees node 3's copy with `state == "joining"` (neither `"in_sync"` nor `"refused" | "failed"`) and repeatedly schedules catch-up jobs for a copy placement no longer wants (and if node 3 is `removed`, `probe_set` keeps probing/retrying it with backoff).

**Fix.**

1. In `place_set`, unconditionally remove any `copy` whose `state == "joining"` and `!wanted.contains(&copy.node_id)` **before** the `if !ready { return Ok(()); }` gate: a `joining` copy has never been part of an ack quorum and holds no data another copy depends on.
2. Also remove any copy on a `removed` node that is `joining`, `lagging`, or `failed` without waiting for `ready` (keeping only `in_sync` copies gated on `ready`, though a `removed` node is gone anyway).

**Trade-offs.** None. Dropping an unwanted `joining` copy immediately saves build slots, network bandwidth, and disk on the node that no longer needs it.

**Source:** [third-node-issues](./third-node-issues.md) H3.

---

## M21. `remove_copy_row`'s "never the last copy" subquery races under `READ COMMITTED`

**Severity:** Medium. **When:** Latent (requires two concurrent `remove_copy_row` calls on the two copies of one set, e.g. from a stale writer + new writer or operator tooling). **Status:** 🟢 Done (2026-12-20, commit `b282f4f6` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `b282f4f6`).** Functions: `store::remove_copy_row` (`crates/surrealastic/src/store.rs`) — after `lock_lease` (kept; C3) it takes every copy row of the set `SELECT 1 FROM repl_copy WHERE set_id = $1 ORDER BY node_id FOR UPDATE`, then counts with a new snapshot (`SELECT count(*) FROM repl_copy WHERE set_id = $1`), rolls back with `false` when one copy or none is left, else runs the plain `DELETE … WHERE set_id = $1 AND node_id = $2`: two removals on one set serialize on the locked rows, the second waits for the first and its count sees the first's committed delete, so it returns false and the set keeps its last copy. The copy rows were chosen over the set's `repl_set` row: the count reads `repl_copy`, and a lock on the set row would also block `add_joining_copy`'s foreign-key check and the set-row writers. The caller `layout.rs::remove_copy_and_databases` is unchanged. One file outside the list, stated and accepted: `crates/surrealastic/src/lib.rs`, one fault-gated line `pub use store::{claim_lease, ensure_lease, remove_copy_row}` (test builds only; `store` is a private module). Test added: `recover.rs::two_copy_removals_at_once_keep_the_last_copy` — Postgres-only (the suite's throwaway Postgres): two `tokio::join!`ed `remove_copy_row` calls per fresh 2-copy set under one lease, up to 200 attempts, exactly one `true` and one row left required every time; before the change: `attempt 1: the removals returned true and true, 0 repl_copy rows left on the set` (`07-fixes/logs/M21-e2e-1.log`, the first form, no widening of the interleaving needed); after: `M21: 200 pairs of removals at once on a 2-copy set` ok (`M21-e2e-2.log`). Commit `2693b19e` (rebased cleanly over M25 and L4 → `79fa2bf5`), merged `b282f4f6`. After the merge on the base: unit 137 + 25 + 6, 138 (fault), 18 venus-graph (`M21-merge-1.log`); whole `recover` 126/126, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 71/71 in one pass, 1084 s (`M21-merge-2.log`). No stalls; the agent was dropped once by the gateway (ECONNRESET) after launching its chain, which finished green meanwhile, and resumed with its context to squash and report. Not measured: a live stale-writer + new-writer scenario (the issue's latent case); the test is Postgres-only, as the Fix allows. Recorded, not done (outside the Fix, one line): `set_copy_positions` (the writer's position sweep, its own task) locks a set's copy rows in `HashMap` order while the removal now locks in `node_id` order — a lock cycle between the two is possible in theory, detected by Postgres after `deadlock_timeout` (1 s), both callers only logging it; `park_set` already stands in the same relation to the sweep; remedy: sort `updates` by `node_id` in `set_copy_positions` (scheduled as a follow-up unit, M21F). The document line (scale.md's replacement-and-join step on copy removal: the lock, the count, the serialization) is for the last wave.

**Where:** `store::remove_copy_row` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. `remove_copy_row` runs:
   `DELETE FROM repl_copy WHERE set_id = $1 AND node_id = $2 AND (SELECT count(*) FROM repl_copy WHERE set_id = $1) > 1`.
2. Suppose a set has 2 rows: `(set, node1)` and `(set, node2)`. Two concurrent transactions run `remove_copy_row(set, node1)` and `remove_copy_row(set, node2)` under Postgres's default `READ COMMITTED` isolation.
3. Both evaluate the subquery against snapshots that see `count(*) = 2 > 1`. Each locks and deletes a *different* row, so neither blocks the other.
4. Both commit, leaving the set with **0** `repl_copy` rows, violating the "never remove a set's last copy" invariant.

**Fix.**

1. Wrap `remove_copy_row` in a transaction that first locks the set's `repl_set` row `FOR UPDATE` (or locks all `repl_copy` rows for `set_id` `FOR UPDATE` ordered by `node_id`), checks the lease fence (C3) and `count(*) > 1`, and then deletes the target row.

**Trade-offs.** Serializes concurrent copy removals on the same `set_id`, which is already what should happen.

**Source:** [third-node-issues](./third-node-issues.md) M3.

---

## M22. `lost` cannot re-run the lost docs in production

**Severity:** Medium. **When:** Live under `venus-graph serve`. **Status:** 🟢 Done (2026-12-20, commit `40ef9826` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `40ef9826`).** Functions: `hooks.rs::Owner::lost` gains `items: &[String]` after `tags` (the `item` strings of the discarded commits' `_layout_commit` rows, in lsn order, repeats kept); `writer.rs::report_lost` reads `_layout_commit:{common+1}..={applied}` (`SELECT items, <string> id AS id`) on the divergent copy's own database, in the same `REPL_CATCHUP_BATCH` windows as the `_repl_log` tags, and hands the items to `lost` (a read that fails fails the snapshot before `lost`, as M24's rule; a set no `Layout` wrote has no `_layout_commit` table, and its tail names no item); `writer.rs::items_from_commits` (new parser, with the unit test `lost_items_come_from_the_layout_commits_in_lsn_order`); `project.rs::GraphOwner::lost` re-queues on a job tag **or** an item, records `lost_items()` and passes the items to `requeue(pool, ws, items)`, which merges each item once into `graph_jobs.dirty_doc_ids` (unioned with the docs a newer flush named, the sidecar's own rule; `wiki_sha` kept on conflict, `''` on a fresh row); `jobs.rs::claim_sha_job` (new) is the same `SKIP LOCKED` claim with `AND cardinality(g.dirty_doc_ids) = 0`, and `serve`'s loop (`main.rs`) claims through it, so a row that names docs is left `pending` for a holder that projects them (`record_sha`, `run_job` and `write_job` unchanged); the five hook implementers adapt (`layout.rs` `SchemaOwner`, `layout_live.rs` `Hooks`, `recover.rs` `Rec`/`FieldOwner`, `GraphOwner`); `lib.rs` exports `claim_sha_job`. Tests added: `recover.rs::lost_hands_over_the_items_of_the_discarded_tail` — before the change: `recover.rs:7235` `left: [], right: [["doc-six", "doc-seven"]]` (`07-fixes/logs/M22-regression-2.log`); after: ok (`M22-regression-5.log`). `enqueue.rs::the_serve_loop_leaves_a_row_that_names_docs` — before (written as the base's loop body): `the row that names docs survives the loop: RowNotFound` (`M22-regression-3.log`); after: ok (`M22-regression-6.log`). `enqueue.rs::a_lost_tail_requeues_its_docs` — before: `error[E0061]: this method takes 2 arguments but 3 arguments were supplied` (`M22-regression-4.log`; the hook had no items); after: ok. Assertions added: `a_behind_copy_does_not_lower_the_common_point` (a Writer-only tail names no item), `graph_copies.rs::divergent` (`lost_items()` equals the discarded commit's `doc_id`s). Files outside the list, stated and accepted: `lib.rs` (one export), `layout.rs` and `layout_live.rs` (the one parameter on the test owners). Commit `061b72b2` (rebased cleanly over L6 and L1; one rustfmt line of the test amended by hand), merged `40ef9826` on 2026-12-19. After the merge on the base: unit 133 + 25 + 6, 133 (fault), 16 venus-graph (`M22-merge-1.log`); whole `recover` 122/122, `live` 18/18, `query` 1/1, `graph_copies` 4/4 (serial), `layout_live` 71/71, `enqueue` 8/8 in one pass, 1101 s (`M22-merge-2.log`). No stalls. Not done, recorded: `wiki_sha` of a fresh re-queued row stays `''` (`last_flushed` holds a `git_sha` per doc, not a wiki sha); no full-reconcile column (the rule is the claim's); `requeue` leaves `attempts`/`last_error` as it finds them; production projection of the re-queued docs is still the next board's (`dirty_doc_ids` in `serve`), the row keeps the docs until then; `project_live` red at its baseline line (`project.rs:346`), not touched. In `serve`'s stderr a lost tail now reads `venus-graph: lost <set>: re-run N job(s), M item(s)`. The document lines (plan.md step 13's hook sentence, scale.md's divergence step and the claim loop's rule) are for the last wave.

**Where:** [plan.md step 13](./plan.md#13-step-graph-copies) ("Graph `lost(set, tags)` hook: re-run the jobs named in the tags (fixture jobs here; `graph_jobs` rows once step 7 is done)"). Code: `GraphOwner::lost` and `requeue` in [project.rs](../../../../crates/venus-graph/src/project.rs), `run_job` in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs), and the claim loop in [main.rs](../../../../crates/venus-graph/src/main.rs).

**Flow.**

1. Under `serve` / `run_job`, every `project` call passes `job.workspace_id` as `job_id` (`jobs.rs`), so every commit in `_repl_log` carries the workspace UUID as its `tag`, not a doc list or flush SHA.
2. When a divergent graph copy is rebuilt, `report_lost` passes `[workspace_id]` to `GraphOwner::lost`.
3. `requeue` runs:
   `INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state) VALUES ($1::uuid, '', '{}', 'pending') ON CONFLICT (workspace_id) DO UPDATE SET state = 'pending', owner = NULL, claimed_at = NULL, fence = NULL`.
4. Two failure modes:
   - If the original `graph_jobs` row was already deleted (or another job committed since), `requeue` inserts `wiki_sha = ''`, `dirty_doc_ids = '{}'`.
   - If a newer row exists, its `dirty_doc_ids` only contains the *newer* flush's docs, not the lost job's docs.
5. `main.rs`'s claim loop picks up the row and calls `record_sha` (which deletes the row without writing anything). Even once extraction (next board) reads `dirty_doc_ids`, an empty array or a newer flush's array does not name the lost docs.

**Fix.** Follows [D16](#d16-how-does-lost-tell-serve-which-docs-to-re-project), taken.

1. Have `surrealastic` (or a layout-level commit-set callback) collect the affected `item` ids from `_layout_commit:{common+1}..` on the divergent copy before it is dropped, alongside the log tags (see D16).
2. In `requeue`, merge those doc ids into `graph_jobs.dirty_doc_ids` (deduplicated) and preserve any existing non-empty `wiki_sha` (or resolve from `last_flushed`).
3. Ensure `serve` never deletes a re-queued row with non-empty `dirty_doc_ids` without projecting them (or marks a full-reconcile flag when `wiki_sha` is empty).

**Trade-offs.** Reading `_layout_commit:{common+1}..` stays small (bounded by the divergent tail) and keeps `surrealastic` free of Venus types (`item` is already an opaque string in `_layout_commit`).

**Decision:** [D16. How `lost` names the docs to re-run](#d16-how-does-lost-tell-serve-which-docs-to-re-project), taken.

**Source:** [graph-copies-review](./graph-copies-review.md) M2.

---

## M23. Late `divergent` on a graph set is dropped by `settle_late`

**Severity:** Medium. **When:** Live. **Status:** 🟢 Done (2026-12-19, commit `ba15f009` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `ba15f009`).** Functions: `Writer::settle_late` (`writer.rs`) — on a late `ApplyStatus::Divergent` every set now takes `Mover::note_out` (`failed` with reason `divergent` at once, then the repair): the shard-only call and the fall-through to `lagging` are gone; `Writer::write` records the targets that were behind on purpose at issue (`copy.catching` under the lock that queues the entry) as `behind`, handed to `settle_late`; `note_out` unchanged — the duplicate-rebuild guard the Fix asks for already exists one level down (`spawn_repair`'s per-copy loop; `rebuild`'s no-op while `catching`); `router.rs` untouched. **One deviation from the Fix as written, reasoned and recorded:** the literal rule ("every late `divergent` is proof") broke three green tests (`fuzzy_export`, `catch_up_from_l0`, H18's `a_joining_copy_starts_from_a_snapshot`) — a copy that was behind on purpose when the entry was issued and was carried past the entry by its own catch-up answers `divergent` while holding the reference's history, and the reply carries no position, so the issue-time fact is the only race-free discriminator; such a copy is left to its catch-up. Tests added: `recover.rs::a_late_divergent_reply_fails_a_copy_behind_the_lsn` — before: `M23: a late divergent only lagged g8000`, `"lagging"`, no rebuild (`07-fixes/logs/M23-regression-2.log`); `a_late_divergent_reply_fails_a_copy_not_behind_the_lsn` — before: `M23: g8000 stayed 'in_sync': its late divergent was dropped` (20 s); after: both ok — `failed`/`divergent` at once, one rebuild (`wait_stage(L0)`, `snapshots() == 1`), then `in_sync` at 11 with entries 10 and 11 under the writer's fence (`M23-regression-3`, `-4`). Commit `dee9ea67` (rebased cleanly over M18 and QR), merged `ba15f009`. After the merge on the base: unit 127 + 25 + 6, 127 (fault), 16 venus-graph (`M23-merge-1.log`); whole `recover` 119/119, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 70/70 in one pass (`M23-merge-2.log`). No stalls; one network drop resumed with the agent's context. Not done: no dedicated test for the exception (pinned by the three existing tests). The document lines (scale.md — divergence, read path step 6) are for the last wave.

**Where:** [scale.md — divergence](../scale.md#divergence) and [scale.md — read path](../scale.md#read-path). Code: `Writer::settle_late` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and `guarded` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Flow.**

1. Three graph copies (`ack` 2): nodes 0 and 4 are at lsn 10 (fence 3); node 5 missed the takeover and holds an unacked entry at lsn 10 (fence 2) while Postgres still lists node 5 `in_sync`.
2. `Writer::write` sends lsn 11 to all three copies. Nodes 0 and 4 commit first → `ack` 2 is met, `write` returns `Ok(11)` and hands node 5's pending reply to `settle_late`.
3. Node 5 replies `ApplyStatus::Divergent`.
4. `settle_late` checks `if shard { mover.note_out(...).await; continue; }` and for non-shards falls through with `failed_transport = false`.
5. `settle_late` checks `copy.applied < lsn && !copy.catching`.
   - If `copy.applied < 11`, it only marks node 5 `lagging` (not `failed`), delaying detection until the probe runs a catch-up.
   - If `copy.applied >= 11` (for instance, node 5 had 2 unacked entries, 10 and 11, under fence 2), `missing` is `false` and `settle_late` **does nothing at all**: node 5 stays `in_sync` in memory and Postgres.
6. Readers keep routing to node 5. Even a fresh read with `min_lsn = 11` passes (`router.rs` checks `applied_lsn < 11`, not `applied_fence`), serving the discarded fence-2 body at lsn 11 until a later write happens to hit lsn 12 and land before ack.

**Fix.**

1. In `settle_late`, handle `ApplyStatus::Divergent` for **every** set (both shards and commit sets) by calling `mover.note_out(&set_id, &node, lsn).await` (which, with H19 fixed, marks the copy `failed` immediately and spawns the rebuild/refill).
2. Guard against duplicate concurrent rebuilds on the same copy (`note_out` checks `copy.state == "failed" || copy.catching` before spawning).

**Trade-offs.** None. A late `divergent` reply is proof of divergence; ignoring it only leaves stale or conflicting rows readable.

**Source:** [graph-copies-review](./graph-copies-review.md) M3.

---

## M24. `common_against` picks the first `in_sync` copy in map order and can skip `lost`

**Severity:** Medium. **When:** Live. **Status:** 🟢 Done (2026-12-18, commit `ecd66448` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-18, commit `ecd66448`).** Functions: `Mover::common_against` and `Mover::ensure_common` (and its call in `spawn_repair`) removed, with `CatchUp.common`; `report_lost(lane, job, source, source_db)` now takes the common point inside `LaneCopy::snapshot`, against the exact `source` the rebuild exports from (the copy `Mover::rebuild` already picks: not the copy itself, not one that is catching, refused, failed, joining or on a node the monitor calls down; `max_by_key((in_sync, applied))`), through the new free `common_point_with` (+ `fences_within`, `COMMON_POINT_BOUND` = 2 s): a read that fails or does not answer in time fails the snapshot, so the repair loop retries instead of completing without `lost`; a copy with nothing above the common point (a `refused` copy rebuilt in place) does not call `lost`. One fault-only hook, `Writer::force_down`. Tests added, `crates/surrealastic/tests/recover.rs`: `a_behind_copy_does_not_lower_the_common_point` — before the change: `lost received tags the set had already acked`, `[["t", "t", "t", "only-g"]]` against `[["only-g"]]` (`07-fixes/logs/M24-regression-1.log`); `a_down_copy_does_not_skip_lost` — before the change: `the rebuild skipped the extra tail: lost was not called`, `0` against `1` (`M24-regression-2.log`); after: both ok (`M24-regression-3.log`, `-4`). Commit `56a20c0a`, merged `ecd66448`. After the merge on the base: unit 122 + 25 + 6, 122 (fault), 14 venus-graph (`M24-merge-1.log`); whole `graph_copies` 4/4, `recover` 111/111, `live` 18/18, `query` 1/1 in one pass (`M24-merge-2.log`). No stalls. Not done: a commit set rebuilt without an owner still returns without `lost` (unchanged, outside the Fix; production always installs an owner).

**Where:** [scale.md — divergence](../scale.md#divergence) ("before that rebuild, the writer reads the copy's entries past the common point and passes their `tag`s to `lost`"). Code: `Mover::common_against` and `report_lost` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. Three graph copies: node 0 is `in_sync` at lsn 50, node 4 is `in_sync` (still within `REPL_LAG_MAX`, or just marked `down` in `Mover.down`) at lsn 45, and node 5 replies `divergent` at lsn 51.
2. `Mover::common_against` selects `reference` with `set.copies.iter().find(|(id, other)| id != node && other.state == "in_sync")` — arbitrary `HashMap` iteration order, ignoring `applied` and `self.down`, with a fallback to *any* other copy (even `failed` or `down`).
3. Two failure modes:
   - **Behind source (node 4 at 45):** `tip = min(51, 45) = 45`. `common_against` returns `Some(45)` instead of `50`. `report_lost` sends jobs 46..=51 to `lost`, causing 5 already-acked jobs to be re-run needlessly.
   - **Unreachable source (node 4 down):** `self.cluster.conn` fails → `common_against` returns `None` → `copy.common` stays `None` → `report_lost` hits `let (Some(common), Some(owner)) = (job.common, ...)` and returns `Ok(())` **without calling `lost` at all**. The divergent copy is rebuilt and its unacked tail is silently discarded.

**Fix.**

1. Use the same source filter as `Mover::rebuild` and `Mover::repair`: exclude `node`, `catching`, `refused_or_failed`, `joining`, and `node_is_down(&self.down, id)`, and pick `max_by_key(|(_, c)| (c.state == "in_sync", c.applied))`.
2. Compute `common` inside `LaneCopy::snapshot` against the **exact `source` copy** that the snapshot is exporting from (which is already connected and proven reachable at `L0`), rather than picking a potentially different copy earlier in `note_out`.
3. If `common` still cannot be determined on a commit-set rebuild with an extra tail, fail the rebuild to retry rather than silently skipping `lost`.

**Trade-offs.** Computing `common` against the snapshot's own `source` also eliminates one redundant choice and guarantees the common point and the exported history come from the same copy.

**Source:** [graph-copies-review](./graph-copies-review.md) M5.

---

## M25. `rederive_head` bypasses quorum and extra-tail rules

**Severity:** Medium. **When:** Live (rare: requires transport failure on every copy while a successor lsn is already issued). **Status:** 🟢 Done (2026-12-20, commit `627a5567` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `627a5567`).** Functions: `writer.rs::rederive_has_quorum` (new, free) — the quorum gate of a rederive: on an `ack` > 1 set `quorum_reached(read_set_need(ack, copies), members, answers)`, the answers being the copies that answered and are neither `joining` nor `refused`/`failed` (D15: an answering copy with no `_repl:state` row counts only when every member answered empty); on an `ack` 1 set, one answer. `Mover::rederive_head` reads `_repl:state` of every non-survivor copy into `Seen` rows (`link::repl_state_row` + `state_answer`, a statement error is not applied 0); too few answers leave `rederive` set with the head untouched (review M4's retry); otherwise it elects with the claim's election — `elect_reference` became a free function over `(cluster, namespace, batch, ack, copies, …)` beside `tail_of` and `fences_range` (the `Writer` methods' bodies moved verbatim; `Writer::elect_reference`/`fences_range` delegate) — so the reference is `reference_of`'s pick (the `lagging` exclusion while enough others answer) verified against every other answering log; the head is the reference's `(applied, applied_fence)`; a copy at the head is `in_sync` again (a `joining` copy is filled, not promoted), one behind it is caught up, one above it or at its lsn under another fence is left for its next write to judge; every extra tail the election found is `failed` as `divergent` with its common point (`fail_at`) before any catch-up picks its source, then repaired (`spawn_repair`: Rebuild, Refill on a shard). Tests added: `recover.rs::a_rederive_waits_for_a_quorum_and_compares_the_logs` — the Flow (the acked pair paused, the graph copy alone at an unacknowledged 11 on another history, two overlapping writes failing on transport): before the change `writer_head` left 11, right 12 — "the rederive moved the head to the one copy that answered" (`07-fixes/logs/M25-e2e-1.log`); after: the head stays 12, the copy is not `in_sync`, the pending rederive elects the pair's 10 and the copy is `failed`/`divergent` and rebuilt (`M25-e2e-3.log`). `recover.rs::a_lagging_copy_with_a_higher_tip_does_not_define_the_head` — before: left 11, right 10 — "the rederive took the lagging copy's higher tip for the head" (`M25-e2e-1.log`); after: the head is the acked pair's (`M25-e2e-3.log`). `writer.rs::tests::a_rederive_of_the_head_needs_a_quorum_of_member_answers` (the pure gate). No fault hook was added (`Paused`, `Writer::force_down`, `Cluster::set_fault(HoldSend | DropConnectionSlowOnce)` and `Writer::writer_head` are on the base). Commit `4ddaa7a1` (the base was its parent), merged `627a5567`. After the merge on the base: unit 137 + 25 + 6, 138 (fault), 16 venus-graph (`M25-merge-1.log`); whole `recover` 125/125, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 71/71 in one pass, 1089 s (`M25-merge-2.log`). No stalls (the agent's own `M25-e2e-2` was stopped by it through tlog's process group on its test's unbounded read of a paused node, `teardown=0`). The gate is deliberately stricter than the Fix's literal "answering copies": the D15 row rule, stated in the code. Not done, recorded: `rederive_reachable` keeps its raw `.max()` — not in the Where or the Fix; it runs from one place (a catch-up whose source vanished mid-job, then `replay_tail`) and has the same shape, so it deserves its own issue; `Mover::finish` marks a copy `in_sync` before its `rederive_head_boxed`, so on that path the `lagging` exclusion does not bite (pre-existing); `rederive_head` still reads the copies of `down` nodes; `Cluster::hold_state` reaches only the live write socket, not the maintenance pool the rederive reads through, so M4's test never exercised a rederive that reaches nothing. The document line (scale.md's writer-takeover step 4: an in-process rederive follows the takeover's read set and election, the D15 row rule, the `failed`/rebuilt extra tail) is for the last wave.

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) step 4 and [recover-spec-review M4](./recover-spec-review.md#m4-the-step-4-limit-text-is-stale-the-code-rederives-in-process). Code: `Mover::rederive_head` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. On a 3-copy graph set (`ack` 2), an overlapping write fails on transport while a newer lsn is already issued, triggering `Mover::rederive_head`.
2. `rederive_head` queries `_repl:state` on every copy without checking `majority`, without excluding `lagging` / `joining` / `failed` copies, and without comparing logs (`elect_reference`).
3. It sets `set.head` and `set.head_fence` to the raw `.max()` across whichever copies answered.
4. If nodes 0 and 4 (holding acked lsn 10) are momentarily unreachable and only node 5 (holding an unacked divergent lsn 11 under an older fence, or a `lagging` copy) answers, `rederive_head` promotes node 5 to `in_sync` at head 11 and starts catch-up for nodes 0 and 4 from node 5.
5. When nodes 0 and 4 return, catch-up's `divergence_point` compares them against node 5 (the source), finds them "divergent" from node 5, and rebuilds them from node 5 — discarding acked history in favor of an unacked tail.

**Fix.**

1. For sets with `ack > 1`, require at least `read_set_need(set.ack, set.copies)` answering non-`joining`, non-`refused_or_failed` copies before changing `set.head`; if fewer answer, leave `set.rederive = true` and retry on the next call.
2. Apply `reference_of` (respecting `lagging` exclusion when enough others answer) instead of raw `.max()`, and verify log agreement when tips differ in fence.

**Trade-offs.** Minimal; reuses the helper functions already in `writer.rs`.

**Source:** [graph-copies-review](./graph-copies-review.md) M6.

---

## L1. Default root credentials and plaintext transport

**Severity:** Low. **Kind:** Security. **When:** Latent (dev publishes on loopback only). **Status:** 🟢 Done (2026-12-19, commit `d290379d` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `d290379d`).** Functions: `Config::check_node_url` (`config.rs`, new): loopback (`127.0.0.0/8`, `::1`, `localhost`) allowed; off loopback a node needs `wss://`/`https://` and a non-default `SURREAL_PASS`, both refusals named in one error (`default_password`, `node_host`, `is_loopback_host`, `tls_scheme`; the `venus`/`venus` defaults moved to named constants); `link::dial_as` (`link.rs`) asks the check before any dial — a refusal is `SendError::Transport` (`refused node url: …`), so a lane counts the copy as not reached, the router ejects and fails over, the monitor counts the node down; `http::parse_endpoint` (`http.rs`, outside the briefed list — the issue names the HTTP path) asks it first; `Monitor::start`'s new `check_nodes` (`monitor.rs`) refuses (`refusing to start: node <id>: …`), so `serve` stops — the review's "refuse to start". The rule is keyed on the password (`SURREAL_PASS=venus` off loopback is refused whatever `SURREAL_USER` is). Tests added, red before / green after: `link::dial_refuses_a_non_loopback_plaintext_node` (before: `error should refuse the node by policy, got: ws 10.0.0.5:x: Invalid URL` — the code dialled; `07-fixes/logs/L1-regression-1.log`), `config::node_url_off_loopback_needs_tls_and_its_own_password`, `config::node_host_reads_scheme_port_and_ipv6`, `http::request_refuses_a_node_off_loopback`, `monitor::check_nodes_refuses_a_node_this_process_may_not_talk_to`. `query.rs`'s black hole `http://192.0.2.1:9` became a silent loopback listener (outside the list, stated). Commit `e27295bd` (rebased cleanly over L6), merged `d290379d`. After the merge on the base: unit 132 + 25 + 6, 132 (fault), 16 venus-graph (`L1-merge-1.log`); whole `recover` 121/121, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 71/71, `third_node` 2/2, `compose` 3/3 in one pass (`L1-merge-2.log`). No stalls. Not done: no live proof of "refuse to start" (`compose.rs` has no Postgres; `check_nodes` is unit-tested with rows); no opt-out knob exists. The document lines (README `serve` env table and the node-url rule; scale.md defaults) are for the last wave.

`Config::from_env` defaults `SURREAL_USER`/`SURREAL_PASS` to `venus`/`venus`, and Compose does the same (`${SURREAL_PASS:-venus}`). Every node is a full SurrealDB server with root access on that credential, and the WebSocket and HTTP paths are plaintext unless the URL says `wss`/`https`.

**Fix.** Refuse to start when the credentials are the defaults and any node URL is not loopback; require `wss`/`https` for a non-loopback node (the design already says so; the code does not check).

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L1.

---

## L2. Numeric environment values wrap silently, and configuration knobs accept zero

**Severity:** Low. **Kind:** Robustness. **When:** Latent (misconfiguration). **Status:** 🟢 Done (2026-12-13, commit `9c1c9058` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `9c1c9058`).** Changed `crates/surrealastic/src/config.rs` (`Config::from_env` delegates to `Config::from_lookup`, logs effective config once via `Once`, enforces per-knob minimums via `lookup_u64_min`/`lookup_u32_min` with `u32::try_from` instead of `as u32`, keeping `0 = off` only for `REPL_LOG_ALERT`, `REPL_LOG_ALERT_BYTES`, `REPL_VERIFY_MS`, `REPL_SWEEP_MS`, `REPL_PLACE`) and `crates/surrealastic/src/writer.rs` (`Writer.lease_until` tracks the deadline monotonically with `Instant` instead of comparing local wall-clock against Postgres's `lease_until`). Added unit test `config::tests::config_knobs_reject_zero_and_u32_wrap` (before: failed on `zero.lease > Duration::ZERO`; after: ok). Base unit tests (`logs/L2-merge-1b.log`) and base live sweep (`logs/sweep-2.log`, `logs/sweep-3.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

**Where:** [scale.md — defaults](../scale.md#defaults). Code: `env_u64` and the `as u32` casts in [config.rs](../../../../crates/surrealastic/src/config.rs); `Writer::write`'s lease check, which compares the local clock with Postgres `lease_until`.

**Flow.** `env_u64("REPL_ENTRY_DOCS", 256) as u32` wraps: `4294967297` becomes `1`, and `REPL_ENTRY_DOCS=4294967296` becomes `0`. The same cast serves `REPL_ENTRY_BYTES`, `REPL_CATCHUP_BATCH`, and `REPL_MAX_BUILDS_PER_NODE`; `graph_copies` is `as u32` too. `REPL_RENEW_MS=0` → a renew per tick in a hot loop; `REPL_PROBE_MS=0` → probe and placement hot loops; `REPL_LEASE_MS=0` → always "lease expired"; `REPL_LOG_RETAIN=0` → the tip row is deleted each run. A host clock more than one lease ahead of Postgres refuses every write while Postgres still shows the lease held.

**Fix.** Per-knob minimums in `Config::from_env`; `u32::try_from(…)` with an error (or the default) on overflow instead of `as`, and a range check per value; log the effective values once; compare against Postgres's clock (`now()` returned by `claim_lease`). **Test:** unit test on `Config` with every knob at 0 and at `u64::MAX`.

**Merges:** scale-audit L2; scale-audit-v2 L5.

---

## L3. `serve` handles only Ctrl-C

**Severity:** Low. **Kind:** Robustness. **When:** Live. **Status:** 🟢 Done (2026-12-20, commit `d082a9de` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `d082a9de`).** Functions: `crates/venus-graph/src/main.rs` `main` — the stop listener is made once, **before** `serve()`, no longer per loop round: on unix two eager `tokio::signal::unix::Signal`s (`SignalKind::interrupt()` = Ctrl-C and `SignalKind::terminate()` = SIGTERM) behind one pinned future the loop selects on (`#[cfg(not(unix))]` keeps `ctrl_c()` alone), so a signal that comes during start-up — while `serve()` already holds `monitor` and perhaps `writer:{ws}` — is kept and ends the loop at its first wait through the same exit path; a new stderr line `venus-graph serve: ready: {held} of {n} writer lease(s) held` once the loop runs; after the loop `served.shutdown().await` instead of a plain drop. `crates/venus-graph/src/project.rs` `Served::shutdown(mut self)` (new): for each workspace whose layout is held, takes and drops the layout (stops its tasks) and, when it was not `is_stopped()` (a stopped writer lost its lease already; it may be another holder's now), expires `writer:{ws}` through `Cluster::expire_lease`; then `Monitor::shutdown`, which releases `monitor` at once through its fence. Why explicit: on this base `Monitor::drop` and `Layout::drop` only stop the tasks — `store::release_lease` has two callers (`Monitor::shutdown` and the writer's renew loop giving back a foreign fence) — so even the old Ctrl-C exit kept both leases for the rest of `REPL_LEASE_MS`. Test added: `graph_copies.rs::serve_releases_leases_on_sigterm` (live; runs the real binary `CARGO_BIN_EXE_venus-graph` with a UUID workspace, pipes its stderr, sends SIGTERM with the `kill` binary once the ready line is printed) — before the change: `graph_copies.rs:402` "L3: leases not given up within 2.03 s of SIGTERM … ran out: Some(10.1 s) after the signal; child: signal: 15 (SIGTERM) (code None)" — the child died by the signal, `monitor` and `writer:{ws}` kept the child as holder and ran out 10.1 s later (`07-fixes/logs/L3-e2e-1.log`); a first fix with the listener still after `serve` failed the same way (`L3-e2e-2.log`: the test's signal landed during start-up — the issue's own window), which is why the listeners moved before `serve`; after: ok in 7.5 s — both leases past within 2 s, exit 0 (`L3-e2e-3.log`). Commit `8790cf5f` (rebased cleanly over M21 → `861dcb23`), merged `d082a9de`. After the merge on the base: unit 18 venus-graph, 137 + 25 + 6 surrealastic (`L3-merge-1.log`); whole `graph_copies` 5/5 (its new test included), `compose` 3/3, `third_node` 2/2, `enqueue` 8/8, `query` 1/1, and `project` 5/6 — `project_live` at its baseline line `project.rs:346` ("graph copy did not come back", the base's own red since 2026-12-14), all in one pass, 524 s (`L3-merge-2.log`). No stalls; the agent was dropped twice by the gateway (a request timeout, then ECONNRESET) and resumed with its context each time. Not done, recorded: `writer:{ws}` is expired by name under the `!is_stopped()` guard, not through the fence-checked `store::release_lease` (`Layout` does not expose its fence; surrealastic was outside this unit's files) — the proper home is a `Layout` method that releases with its own fence, a follow-up in surrealastic; behaviour note: a Ctrl-C during start-up is now kept like a SIGTERM (honoured once `serve` returned) instead of killing at once, and a non-unix build still registers Ctrl-C only at the loop's first poll; SIGKILL or a crash still leaves the leases to run out; not measured: how long `serve` runs after the leases are taken (the test waits for the ready line). The document line (the README's `serve` section: the two signals, the one exit path, the stand-by's next try within `REPL_RENEW_MS`, the ready line) is for the last wave.

`main` selects on `ctrl_c()`. A supervisor's SIGTERM ends the process without `Monitor::shutdown` (which releases the monitor lease at once) and without dropping the layouts; the stand-by process waits one lease (10 s) instead of taking over at once.

**Fix.** Select on `SIGTERM` as well and run the same shutdown path.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L4.

---

## L4. The dev shape is seeded into every deployment, and `GRAPH_COPIES` is unvalidated

**Severity:** Low. **Role:** Architect. **Kind:** Deployment. **When:** Latent (production node ids or hosts differ from `0,1,2,4,5` at loopback; non-dev deployments, or a misconfigured `GRAPH_COPIES`). **Status:** 🟢 Done (2026-12-20, commit `47b50377` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `47b50377`).** Functions (`crates/venus-graph/src/allocation.rs` unless named): `dev_shape` (new) — the dev shape (nodes 0, 1, 2; 4, 5 under `GRAPH_COPIES > 1`) is seeded only under `VENUS_GRAPH_DEV_SHAPE=1|true` (`dev_shape_flag`), or when `repl_node` is empty, or when pool `graph` holds no row that is not one of the dev tuples (`is_dev_node`: id, pool, url and zone alike — the Fix's rule as written); `seed_nodes` and `graph_copies_pool` both go through it, one `eprintln` naming the flag when it skips. `graph_zones` (new) counts the distinct zones of pool `graph`'s rows that are not `draining`/`removed`, and `graph_copies_pool` refuses `copies` above it before the UPDATE ("pool graph has N distinct zone(s), and a set of M copies could never be green"), so `ack = copies/2 + 1` can never exceed the zones (with `copies <= zones`); `set_graph_copies(ws, 4)` on three zones is refused. `members` is now `async` and reads `repl_node` of the pool (`node_id, zone, weight, state`) instead of the `NODES` constant; `ensure_wiki_pool` homes a wiki's commit and shard sets by rendezvous over those members and refuses a set with no home ("join a graph node first"). `migrate_allocation` seeds no fixture wiki any more — the suites that relied on it seed it themselves (`schema.rs::allocation`, `third_node.rs::build_env`: `ensure_wiki(pg, WORKSPACE_ID, 2, 1)`). `validate_workspace_uuid` / `served_workspaces` (new): `main.rs` parses `VENUS_GRAPH_WORKSPACES` through it (each a hyphenated UUID, refused before anything is migrated: "invalid workspace id …: must be a hyphenated UUID"; `serve` keeps the test form for the suites; `validate_workspace_id` (M2) unchanged, `jobs.rs` untouched); `lib.rs` exports `served_workspaces` (the one export added, `main.rs` needs it). The `%`/`_` bullet (`left(set_id, length($1)) = $1`) was already on the base as M2's `starts_with` (`84fe06ee`): the SQL is unchanged and the test is a guard. Tests added (`crates/venus-graph/tests/schema.rs`, Postgres-only through the suite's throwaway Postgres): `l4_migrate_seeds_no_dev_node_beside_a_real_one` — before the change: `left: ["0", "1", "2", "3"] right: ["3"]` (`07-fixes/logs/L4-e2e-1.log`); after: ok (`L4-e2e-4.log`). `l4_graph_copies_are_bounded_by_the_zones_of_pool_graph` — before: `four copies on three zones: ()` (`set_graph_copies(ws, 4)` returned Ok and seeded loopback nodes 4 and 5 beside 7, 8, 9); after: refused, the set unchanged at (1, 1), then 3 accepted at (3, 1) with no node seeded. `l4_new_wiki_homes_its_copies_on_repl_node` — before: `left: ["0"] right: ["7"]`; after: the commit copy on 7, the shard set's copies on 8 and 9, no node 0/1/2. `l4_serve_refuses_a_non_uuid_workspace_at_start_up` (runs `CARGO_BIN_EXE_venus-graph`) — before: the binary went on to Postgres (`repl map / connect postgres`); after: "must be a hyphenated UUID" first, a UUID list still reaches Postgres. `l4_prefix_matches_stay_literal` — green before and after (the guard). Unit: `served_workspaces_are_hyphenated_uuids`, `dev_flag_and_dev_nodes`. Commit `6951e576` (rebased cleanly over M25 → `54133457`), merged `47b50377`. After the merge on the base: unit 18 venus-graph, 137 + 25 + 6 surrealastic (`L4-merge-1.log`); whole `schema` 10/10, `third_node` 2/2, `graph_copies` 4/4, `compose` 3/3, `enqueue` 8/8, `query` 1/1 in one pass, 380 s (`L4-merge-2.log`; no `crates/surrealastic/src` change, so the surrealistic live suites were not run). No stalls. Not done, recorded: no even-count warning for `copies = 2` (the Fix names it in the Flow, not in its bullets); the seeding rule is the Fix's literal text — a deployment that joins only search nodes before its first `serve` start still gets node 0 seeded into the empty graph pool (the stricter "no non-dev node in any pool" is a one-line change of `dev_shape`); under `GRAPH_COPIES > 1` above the graph zones `migrate_allocation`/`ensure_wiki` now fail fast at `serve`'s start instead of creating a never-green set. The base's own reds, recorded and not fixed: `recon`'s `copies`/`coverage` (document assertions on scale.md's D14 wording and plan.md's step 10), `project_live` (`project.rs:346`), `monitor_live` (`monitor.rs:229`). The document lines (plan.md's shape and step 13 wording, the README env rows for `VENUS_GRAPH_WORKSPACES`, `VENUS_GRAPH_DEV_SHAPE` and `GRAPH_COPIES`, scale.md's replacement-and-join step, the compose comment) are for the last wave.

**Where:** [plan.md — shape](./plan.md#shape) ("In dev, `node_id` is the port minus 28730"), [plan.md step 13](./plan.md#13-step-graph-copies) ("`GRAPH_COPIES` (1 by default, 3 on this profile), `ack` a majority"), [scale.md — replacement and join](../scale.md#replacement-and-join) (ids from `repl_node_seq`). Code: `migrate_allocation` → `seed_nodes`, `GRAPH_NODES`, `graph_copies_pool`, `graph_ack`, `set_graph_copies`, `ensure_wiki_pool` → `members()` from the `NODES` constant rather than `repl_node`, `wiki_layout` / `copy_pairs` with unescaped `%`/`_`, and a non-UUID workspace that makes `claim_job`'s `$3::uuid` error every second, all in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs); [docker-compose.yml](../../../../docker-compose.yml).

**Flow.**

1. Every `serve` start inserts loopback nodes `0,1,2` as `up`, and under `GRAPH_COPIES > 1` `seed_nodes` and `graph_copies_pool` unconditionally insert `("4", "graph", "http://127.0.0.1:28734", "4")` and `("5", "graph", "http://127.0.0.1:28735", "5")` too, colliding with real ids. In any multi-host deployment where real graph nodes were joined via `Cluster::join_node`, migrating with `GRAPH_COPIES=3` injects two bogus localhost nodes into the `graph` pool that placement will try to assign copies to.
2. A new wiki's copies are homed on the seeded nodes until placement moves them; the monitor probes phantoms and marks them `down`; `pool_health` is red meanwhile. The fixture wiki is seeded whenever nothing was carried.
3. `set_graph_copies` does not validate `copies` against the number of distinct zones in pool `graph` (or warn on even counts like `copies = 2`, where `graph_ack(2) = 2` gives zero fault tolerance). Setting `GRAPH_COPIES=4` on 3 nodes sets `copies = 4, ack = 3`: the set can never be green and loses writes on any single node failure.
4. plan.md states "`GRAPH_COPIES` (1 by default, 3 on this profile)", but `docker-compose.yml` only mentions `GRAPH_COPIES=3` in a comment; there is no `venus-graph` service or env setting wired to the `graph` profile.

**Fix.** Seed only under an explicit dev flag, when `repl_node` is empty, or when the `graph` pool has no non-dev nodes; read members from `repl_node`; seed the fixture wiki only in tests; validate `copies >= 1` and `copies <= distinct zones in pool graph` in `set_graph_copies` (reject `ack > available zones`); `left(set_id, length($1)) = $1` for the prefix matches ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)); validate workspace ids as UUIDs at start-up; align plan.md's wording with compose (or add `GRAPH_COPIES` to the env documentation). **Test:** Postgres-only: `migrate_allocation` twice with a pre-existing `repl_node` set `{"3"}` inserts no `0` row; `set_graph_copies(ws, 4)` on three graph zones is refused.

**Merges:** scale-audit-v2 L2; graph-copies-review L1.

---

## L5. Node ids sort as text

**Severity:** Low. **Kind:** Robustness. **When:** Latent (ten or more nodes). **Status:** 🟢 Done (2026-12-12, commit `e271eab2` on `sg-search-cluster`). [Back to summary](#issues)

`repl_node.node

**Actual (2026-12-12, commit `e271eab2`).** `store.rs`: `cmp_node_id` sorts a numeric id (`^[0-9]{1,18}$`) as a number and anything else lexically after the numeric ones; the five `ORDER BY node_id` queries (`load_nodes`, `pool_nodes`, `load_node_ages`, `load_copies`, `copy_fingerprint`) order by `CASE WHEN node_id ~ '^[0-9]{1,18}$' THEN node_id::bigint END NULLS LAST, node_id`. `writer.rs` `copies_at_head` and `verify_rows` (whose reference is the first copy in node order) and `router.rs` `sorted_ids` and `pick_pair` sort with it. A non-numeric id is kept, not refused: the live suites themselves use ids such as `n28731` and `g8000`. Tests added: `tests/recover.rs` `node_ids_sort_numerically` (before: `[10, 2, n_alpha]`; after: `[2, 10, n_alpha]`); in-module `cmp_node_id` tests. Commit `e271eab2` (the merge of `d2824c9f`, rebased over the base after the M1 revert: one `use` line in the tests of `store.rs`). After the merge: unit 80 + 24 + 6 + 11 and the test on the base. On the branch `recover` passed whole (94, `L5-e2e-2`) with one timing flake: `a_one_off_body_error_is_not_a_refusal` failed once in the full run and passed filtered (`L5-e2e-4`, again on the rebased branch `L5-verify-3`) — recorded as flaky under the load of that run, not investigated further. No stalls._id` is text and `load_copies`, `pool_nodes`, and `Writer::copies_at_head` order by it, so `10` sorts before `2`. "The first copy in node order" (`verify_rows` picks its reference that way) and every `ORDER BY node_id` are then not in numeric order. Deterministic, so not a correctness bug; an `ORDER BY node_id::bigint` (ids are digits) makes the order the one people read.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L8.

---

## L6. An epoch flip opens `in_sync` copies on empty databases

**Severity:** Low. **Kind:** Robustness. **When:** Latent (every graph copy wiped and rebuilt). **Status:** 🟢 Done (2026-12-19, commit `051ccccb` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `051ccccb`).** Functions: `flip_epoch` (`layout.rs`) inserts the new epoch's copies `joining` instead of `in_sync`; `Inner.flipped` (new), set by `Layout::open` when it ran `flip_epoch`; `Inner::opened_copies_in_sync(shard)` (new) moves the shard's `joining` copies to `in_sync` through `writer.align_copy(set, node, 0, 0)` — the `repl_copy` write D14's `promote_ack` counts — gated on `flipped` so a placement-added `joining` copy mid-fill is untouched; called from `rebuild_queue` at `head == 0` (every real flip: `restarted` needs every read copy empty and `GraphOwner::rebuild` is a no-op, so the copies are `in_sync` before `open` returns) and from `rebuild_shard` once `replay_tail` returned `Ok` (the head > 0 case and the pump's retry). A fault-only `hold_queue_rebuild` hook. Test added: `layout_live.rs::a_flipped_epoch_opens_its_copies_joining_until_the_queue_rebuild_is_done` — before the change: `layout_live.rs:2607: … on n28731 reads in_sync before anything was replayed` (`07-fixes/logs/L6-regression-1.log`); after: ok (`L6-regression-2`). Commit `c43356f6` (rebased cleanly over M2F and L19), merged `051ccccb`. After the merge on the base: unit 127 + 25 + 6, 127 (fault), 16 venus-graph (`L6-merge-1.log`); whole `layout_live` 71/71, `recover` 121/121, `live` 18/18, `query` 1/1, `graph_copies` 4/4 in one pass (`L6-merge-2.log`). No stalls. Not done, recorded: the longer "re-projection" window (copies `in_sync` on an empty history while the owner re-projects after a flip) is job-runner progress no copy state expresses; `Mover::start`'s no-source fallback finishes a shard copy `in_sync` even when its `replay_tail` failed, and `catch_up` returns `Ok(0)` at shard head 0 — a flip's copy whose open-time rebuild failed is `in_sync` on empty rows until the pump's retry (not a regression; a possible follow-up). The document line (recover.md's epoch-flip step) is for the last wave.

`flip_epoch` inserts the new epoch's copies as `in_sync` before their databases exist. `ensure_schema` creates the databases, then `rebuild_queue` replays the history into them; until the replay ends, the copies are `in_sync` and empty, so a word search on the new epoch returns no rows from those shards with no `partial`. **Fix.** Insert the new epoch's copies as `joining` and let `rebuild_queue` (or `align_copy`) move them to `in_sync` once the replay reaches the head.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L9.

---

## L7. SQL text and node responses reach the log

**Severity:** Low. **Kind:** Security / info. **When:** Live. **Status:** 🟢 Done (2026-12-13, commit `2c8c9dde` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `2c8c9dde`).** Changed `crates/surrealastic/src/link.rs` (added `sql_summary` returning first keyword + byte length and used it in `query_json_last`, `query_json_with`, `exec`, and `raw` error contexts), `crates/surrealastic/src/http.rs` (replaced `PreviewReader` with `CountingReader`/`ImportOutcome` so `/import` errors report only HTTP status, failing statement index, and byte count without raw response payload), and `crates/venus-graph/src/project.rs` (`GraphOwner::lost` logs `jobs.len()` instead of job tags). Added unit tests `http::tests::import_error_does_not_echo_node_response_payload` (before: failed echoing `SENSITIVE_ROW_PAYLOAD_12345`; after: ok) and `link::tests::sql_summary_keeps_only_keyword_and_byte_length`. Base unit tests (`logs/L7-merge-1.log`) and base live sweep (`logs/sweep-2.log`, `logs/sweep-3.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

`query_json`, `exec`, and `raw` add the whole statement to the error context (`query {sql}`); `http::import` logs up to 400 characters of the node's response; `GraphOwner::lost` prints the tags. Read statements carry no data today, but a read built from a caller's text (M17) would, and an import response can echo rows. Keep the statement's first keyword and its length in the context, not its text; log tag counts, not tags.

**Source:** [scale-audit-pass1](./scale-audit-pass1.md) L10.

---

## L8. Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry and a paused copy hangs the job runner

**Severity:** Low. **Role:** Performance. **When:** Latent (a node that drops packets without a reset: crash, pause, partition). **Status:** 🟢 Done (2026-12-21, commit `c82e087f` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-21, commit `c82e087f`).** Functions: `link.rs` — `DIAL_TIMEOUT` (pub const, 8 s, a send's bound: connect and sign-in share it on every socket) and `KEPT_MAX` (2 s, the most a kept unanswered dial lasts); `Unanswered` + `unanswered()` (the error of a dial past the bound — a transport error whose text says "the dial timed out", told from a refusal); `dial_as` wraps `connect_and_sign_in` in `tokio::time::timeout(DIAL_TIMEOUT, …)` and fails `Unanswered` past it, each phase logged when it takes over 500 ms (`surrealastic: dial <url>: {connect,sign-in} took X`); `transport()` moved here from `writer.rs`; `SendError::cause()`. `cluster.rs` — `Inner.dial_gate` (the `DialGate`: one dial lock per socket class and node, so every lane of a node and the monitor's probe share one dial), `Cluster::conn` (a first send — answered by the kept failure), `conn_fresh` (a resend or a replay — dials), `conn_with`; the maintenance and read pools dial as before (a lock there moved the router's read split to 667/333) and never consume the kept failure. `monitor.rs` — `probe_node` hands the gate to `cached_reader` (one call site, outside the listed files). `writer.rs` — `read_one` treats a kept unanswered dial as a pause (`Miss`), `refused_host` does not; `Job::Entry.resend`, `LaneClosed`, `LaneTx` (the lane's sending end with the count of jobs not yet taken; `CopyRt.tx`, `LaneCopy.queued`; `spawn_lane` counts a job off on receipt); `Writer::write` marks a catching copy holding `lag_entries` jobs `lagging` instead of taking the entry; `LaneCopy::send(entry, fence, fresh)` dials fresh for a resend; `report_lost`'s `common_against` path bounds the copy's socket, its state read and each tail page at 2 s. `lib.rs` exports `DIAL_TIMEOUT`. **Two deviations from the Fix's text, both measured on this harness:** the bound is 8 s (a send's), not ~2 s — loopback container connects took 0.87–1.90 s under load and over 2 s right after a restart, and a 2 s bound marked such copies `refused` and failed `query_live`; the per-entry cost the issue names is removed by the negative cache, not by a shorter bound. And the kept failure answers first sends only: served to the pools or to resends it read a just-unpaused node as empty (the 90-minute `recover` hang of the first chain) or made the refusal ladder fire 16 s into a 17 s pause. Test added: `recover.rs::a_black_holed_node_costs_one_dial_and_the_dial_bound_not_eight_seconds_per_entry` (with `Blackhole`, a loopback listener that accepts and never speaks — on loopback because L1 refuses an off-loopback plaintext url before the dial) — before, on the base's sources: `conn` to the black hole did not return within 3 s, five senders at once did not return and `dials()` grew by 5, the catch-up did not end within 10 s (`07-fixes/logs/L8-e2e-1.log`); after: `Unanswered` at 8.00 s with `dials()` +1, five senders answered by the kept dial in 0.5 ms with 0 dials, the catch-up ends at the bound, 4 of the 5 queued entries reach the lane and the fifth finds the copy `lagging` (`L8-e2e-32.log`, `L8-e2e-41.log`). Unit: `an_unanswered_dial_is_kept_for_one_probe_interval_for_its_url`, `the_dial_lock_is_per_class_and_node`, `a_kept_dial_failure_still_tells_a_pause_from_a_stopped_host`, `the_gate_keeps_a_failure_until_it_is_forgotten`, `a_dial_to_a_black_hole_ends_at_the_bound_unanswered`. Commit `c692f208` (rebased over M16 with two conflicts — M14's `drop_previous_later` beside L8's `#[allow]` on `spawn_lane`, and M21F's and L8's tests appended at the same spot — both kept, the orchestrator's resolution → `6eaaf373`), merged `c82e087f`. After the merge on the base: unit 151 + 25 + 6, 156 (fault), 19 venus-graph (`L8-merge-1.log`); whole `recover` 129/129, `live` 18/18, `query` 1/1, `graph_copies` 5/5, `layout_live` 71/71, `third_node` 2/2 in one pass, 5244 s (`L8-merge-2.log`; the `live` suite's TLS readiness loop was slow on the daemon — `docker exec` at 15 s a call — an environmental stall, not the fix's). Stalls: the first one-lease chain hung 90 minutes in parallel `recover` (the kept failure served to a pool caller right after an unpause; `99-integration.md` Stalls, `logs/L8/stall-1/`), not reproduced after the fix — `recover` whole passed three times since; seven suite logs void (ran from the main checkout by a script without `cd`); the agent was dropped twice by the gateway and resumed with its context. Clippy 222 = the base's 223 minus `spawn_lane`'s now-allowed `too_many_arguments`. Not done, recorded: reads and writes on an open socket to a paused node (`run_body`, a catch-up's reads) stay unbounded — not in the Fix, and the SDK's `query_timeout` does not reach the WebSocket engine, a fact for scale.md; `dial_wss` untouched; no knob added (`DIAL_TIMEOUT`, `KEPT_MAX` constants; `REPL_PROBE_MS`, `REPL_LAG_MAX` reused); the exact stall point of the 90-minute parallel run is unknown; `monitor_live` red at its baseline. The document lines (scale.md's dial rules: the bound and its reason, the single-flight, the negative cache and whom it answers, the queue cap, the 2 s `common_against` bound, the dial-phase log line) are for the last wave.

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

**Severity:** Low. **Role:** Security / Robustness. **When:** Latent. **Status:** 🟢 Done (2026-12-19, commit `ec7ba599` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `ec7ba599`).** Functions: `holder_name` (`venus-graph/src/project.rs`) — `{VENUS_GRAPH_HOLDER or venus-graph}-{host}-{pid}-{start:x}`, the start nonce read once per process (`OnceLock`), so two processes with one configured value never share a lease; `Router::freeze_map`, `Router::testing_copy_urls`, `Router::testing_node_url` (`router.rs`), `surrealastic::apply`, `surrealastic::raw` (`lib.rs`) and `link::apply` exist only under `fault`; `LaneCopy::catch_up` (`writer.rs`) calls `wait.as_mut().enable()` before the source read; `Writer::write`'s `lags` loop calls `mark_lagging` and logs a failed `set_copy_state` instead of `?`, so the write returns its lsn; `Writer::admit_unseen` resets `unseen_since` when an unseen copy answers. One fault hook, `Cluster::fail_copy_states` (`store.rs`/`cluster.rs`). Test callers of the gated functions in `venus-graph/tests/query.rs` and `enqueue.rs` gated with them (outside the briefed list, stated and accepted). Tests added: `project.rs::holder_tests::configured_name_is_per_process` — before: `the configured name carries the per-process tail`, `"ops"` against `"ops-box-74600-…"`; `two_processes_one_configured_name` — before: `two processes, one name: ops` (`07-fixes/logs/L9-regression-1.log`); `recover.rs::a_failed_lagging_state_write_does_not_fail_the_write` — before: `L9: a failed state write must not fail the write: injected copy state failure` (`L9-regression-3.log`); `recover.rs::an_unseen_copy_is_silent_for_down_since_it_was_last_seen` — before: `n28732 silent for 1s, left out` at once after the sighting (`L9-regression-4`, `-5`); after: all ok. Bullets 2 and 3 have no test of their own: 2 is proved by `cargo check -p surrealastic --all-targets` without `fault` (exit 0, no warning), 3 is a scheduling race proved by reasoning and the whole catch-up suites. Commit `6057b2c1` (rebased cleanly over L14), merged `ec7ba599`. After the merge on the base: unit 122 + 25 + 6, 122 (fault), 16 venus-graph (`L9-merge-1.log`); the first live chain (`L9-merge-2.log`) stopped at one harness setup flake — `a_joining_copy_starts_from_a_snapshot`'s `graph_up()` saw `venus-surreal-graph-1` unhealthy one second after another test had restarted it — re-run filtered 1/1 (`L9-merge-3.log`), then whole `recover` 116/116, `live` 18/18, `query` 1/1, `graph_copies` 4/4 (serial), `enqueue` 6/6, `layout_live` 70/70 in one pass (`L9-merge-4.log`). No stalls; three gateway drops resumed with the agent's context. **Not done, recorded:** `graph_copies` whole in parallel-thread mode fails by test order — a race of the suite on the base, proved by an interleaved A/B on `83913215` (`L9-base-graph_copies-1.log` 2 of 4, `-2.log` 4 of 4); harness unit QG closes it. `admit_unseen` never admits an unseen copy behind the head (`Mover::start` bails `unseen copy`, since `e05918b0`); `Router::testing_reset` is also public in release builds (not in the issue's five); venus-graph's suites lack `required-features = ["fault"]` (41 E0599 in a feature-less `--all-targets` check, pre-existing). The document lines (README's `VENUS_GRAPH_HOLDER` row, `monitor-issues.md:57`, recover.md steps 1 and 5, scale.md's write path) are for the last wave.

- **A shared `VENUS_GRAPH_HOLDER`.** `holder_name` returns the configured name verbatim and `claim_lease` treats the same holder as a renewal; two processes with one configured name both hold one fence and are both "the writer" (monitor review H2 fixed the pid case; the configured case is unenforced). With it, a panicking job leaves the row `pending` with that fixed owner on every restart ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever), [M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies)). Fix: append a per-process nonce even when configured.
- **Public testing surface in release builds.** `testing_copy_urls`, `testing_node_url`, `freeze_map`, `raw`, and `apply` are public in release builds: a caller can redirect reads and the root signin to any URL. Fix: gate them under `fault`.
- **A `Notified` pinned without `enable()`.** `LaneCopy::catch_up` pins a `Notified` before the source read but never calls `enable()`, so a `notify_waiters()` before the first poll is lost and the wait can run to `SOURCE_WAIT` (8 s). The write gate has the same shape without a yield, so it is safe in practice. Fix: `wait.as_mut().enable()`.
- **A Postgres error after the entry is issued.** `Writer::write`'s `lags` loop propagates a failed `set_copy_state` for a lagging copy with `?`, so the caller gets `Err` (and `unsettle` drops) while copies may still commit; `occupied` is never set, the copy is not settled, and the job is re-run at a new lsn — an input to [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there). Fix: log and continue, as the `mark_lagging` branch (the resend branch) in the same function does.
- **`unseen_since` is never reset.** `admit_unseen`'s "silent for `down`" is measured from the claim: `unseen_since` is set once in `load_set` and never reset, contrary to its comment ([recover.md step 5](./recover.md#5-takeover), Done). Fix: reset it whenever the copy is seen.

**Merges:** scale-audit-skilled L1 (the holder and Postgres-error bullets); scale-audit-v2 L6 (three bullets) and L8 (the public-API bullet).

---

## L10. `Cluster::ensure` recreates the old database name after every switch

**Severity:** Low. **Role:** Architect. **When:** Latent (any copy rebuilt into a `__f{fence}` database). **Status:** 🟢 Done (2026-12-12, commit `fa14c583` on `sg-search-cluster`). [Back to summary](#issues)

`Cl

**Actual (2026-12-12, commit `fa14c583`).** Changed `crates/surrealastic/src/cluster.rs` (`Cluster::ensure` ensures each copy's live database name from its state row rather than the set's base name after a snapshot switch). Added regression test `ensure_uses_live_database_after_switch` in `crates/surrealastic/tests/recover.rs` (failed before the change on the switched copy, passed after). Base unit tests (`logs/run-unit-3.log`: 92 + 25 + 6 + 12) and base sweep `logs/sweep-1.log` (`recover` 100/100, `live` 17/17, `query` 1/1, `layout_live` 58/58) passed.uster::ensure` runs `link::ensure` on `repl_set.database`, not the database a copy serves; `ensure_one` calls it at every `Layout::open`. After a copy switched to `ws_1_0__1__f7` and the old `ws_1_0` was dropped, the next open re-creates `ws_1_0` as an empty shell with a state row at 0. `built_databases` never lists the set's own name, so nothing removes it. **Fix:** pass each copy's `copy.database` to `Cluster::ensure`. **Test:** rebuild a copy, drop its old database, reopen; `INFO FOR NS` must not list the old name.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L2.

---

## L11. The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets

**Severity:** Low. **Role:** Performance. **When:** Live (default `REPL_VERIFY_MS`; cost grows with tables, row size, and shard count). **Status:** 🔴 Open. [Back to summary](#issues)

`Inner::verify_all` runs inline on the probe task after `probe_all`, so no probe tick happens while it runs; per set it reads `INFO FOR DB`, then per copy two `_repl:state` reads, then per table two `maint_raw` calls whose 50 rows (with heading bodies) are formatted to `String` and compared, under the 400 ms bound. A busy set moves between the before and after reads and the check is dropped. **Fix:** move `verify_all` to its own task; compare a server-side digest (`id`, `indexed_sha`, `string::len(body)`, `body_hash`, folded into one hash per table) and read full rows only after a mismatch; skip a set whose position moved since the last tick before any table read. **Test:** monitor harness with `verify = 1 s` and 50 headings × 10 KB bodies; count bytes read before and after.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L3.

---

## L12. `query_json` makes three copies of every result set; items are cloned about eight times before the first send

**Severity:** Low. **Role:** Performance. **When:** Live. **Status:** 🟢 Done (2026-12-20, commit `564d91b7` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-20, commit `564d91b7`).** Functions: `link.rs` — `result_to_json(value, display_fallback)` (new, shared by `query_json_with` and `query_json_last`): `from_value` by value; a result is formatted first only on the `Display` fallback and only for a value holding a kind `from_value` refuses (`converts_to_json` lists the kinds verified to convert on surrealdb 2.7.0 — None, Null, Bool, Number, Strand, Duration, Datetime, Array, Object, recursively; the probe showed `from_value` refuses not only record ids but `Uuid`, `Geometry`, `Bytes` and every non-data kind); `query_json_last` skips `NONE` by M13's `matches!` instead of `text == "NONE"`. `router.rs` — `spawn_query` and `read_set` return `serde_json::Value` (before: the value's `to_string()`), `read_layout` formats per shard into `ReadOut.rows` (the public struct kept). venus-graph `query.rs` — `exact` and `hydrate` take the `Value` by value (no `from_str`); `search` still parses `read_layout`'s text. `body.rs` — `Sizes { sql, params_json, statements_json }` in a `OnceLock` beside M13's caches (reset in `invalidate`), built by a no-alloc walk (`json_len`/`object_len`/`escaped_len`/`number_len`) that equals `to_vec`/`to_string` byte for byte; `byte_len()` and the new `logged_len()` read it; `append_body(self, other: Body)` moves the other body's parameters (`append(&Body)` kept for `tests/pure.rs`). `layout.rs` — `Vec<Item>` by value through `commit_chunks` → `fan_out` → `group_items` → `apply_in_order` → `drain_queue` → `pack_items` → `shard_body`; `drain_queue` takes the head's items with `mem::take` (the head stays queued, put back on failure, removed on success); `log_rows` sorts by reference; `item_bytes` = `logged_len()`. The review's named clone sites removed: `query_json`'s and `query_json_last`'s `to_string()` + `clone()`, `entries_from_log`'s row-array clone, the router's `to_string()` and venus-graph's `from_str`, `commit_chunks`' `to_vec()`/`clone()`, `group_items`' clone, `fan_out`'s `cloned()`, `apply_in_order`'s two `to_vec()`, `drain_queue`'s `items.clone()`, `pack_items`' clone, `Body::append`'s parameter clone, `item_bytes`' serialisation, `chunk_item_bytes`' and `byte_len`'s `to_vec`. Left, with the reason: `push_item`'s bound body and `push_manifest`'s per-item JSON (inherent: the commit entry binds each item body once and `_layout_commit` lists each item once), `unparked`'s one copy (the retry queue needs the items after the body consumed them), `read_layout`'s text (the public struct; only `search` parses it). The test callers of `read_set` outside `src` got one `.map(|value| value.to_string())` each where they assert on the text (`venus-graph/tests/query.rs`, `graph_copies.rs`, `surrealastic/tests/live.rs`, `layout_live.rs`), and `surrealastic/tests/layout.rs:51` one token (`pack_items(items, ..)`) — stated and accepted. Tests added: `layout::tests::an_item_body_is_copied_once_before_the_first_send` (fault) — before the change: `(13, 21)` copies of 4 item bodies (commit path, shard path) against `(4, 0)` expected (`07-fixes/logs/L12-regression-2.log`, `-3.log`); after: ok (`L12-regression-4.log`). `link::tests::a_result_set_is_not_copied_on_its_way_to_json` — before: `left: 2, right: 0`; after: 0. Guards new with the change: `link::tests::the_kinds_from_value_refuses_are_not_listed`, `body::tests::byte_len_and_logged_len_are_the_serialisation_and_copy_nothing` (the estimator against `to_vec`/`to_string` on ints, floats incl. subnormals, escapes, unicode, nesting), `body::tests::append_body_moves_the_other_body_and_renames_its_parameters`, venus-graph `query::tests::rows_come_from_a_reply_or_from_the_layout_text`. **Measured** (deterministic counts, fault-build thread-local counters at the copy sites — `body::body_copies()`, `link::result_copies()`; command `cargo test -p surrealastic --lib --features fault -- copied --nocapture`; Apple Mac, Darwin 25.6.0, rustc/cargo 1.98.1 as pinned; 2026-12-20): one converting result set through `query_json`/`query_json_last` — before **2** copies (format + clone), after **0** (a row `from_value` refuses: 2 → 1, the `Display` text); `read_set`'s `to_string()` and venus-graph's `from_str` — 1 + 1 → 0 + 0 (by inspection, both calls removed); 4 item bodies, `commit_chunks` → the commit entry — before **13**, after **4** (one per item: the body the entry binds); 4 item bodies, the chunk's items → the shard body — before **21**, after **0**. The live (async) part of the write path is not counted (a thread-local counter would pick up the writer's own copies); by reading, no `.clone()`/`to_vec()`/`cloned()` is left in `fan_out`, `apply_in_order`, `drain_queue`, `group_items` (one shard), `pack_items`, `shard_body`. Commit `ff22b801` (six WIP commits squashed; rebased cleanly over M21 and L3 → `bbeac8ea`), merged `564d91b7`. After the merge on the base: unit 138 + 25 + 6, 143 (fault), 19 venus-graph (`L12-merge-1.log`); whole `recover` 126/126, `live` 18/18, `query` 1/1, `graph_copies` 5/5 (`L12-merge-2.log`), `layout_live` 71/71 twice in the interleaved A/B on this very commit (`ab-keycoll-whole-564d91b7-1/-2.log`) — the first whole run of the chain, `L12-merge-2.log`, had failed 2 of 71 with `key collision` on a fresh scratch's first write (`a_gone_reference_abandons_the_tip`, `a_catch_up_stops_when_its_node_goes_down`) under the load of two concurrent builds; the message occurs in no earlier log of this run and did not reproduce in 3 whole + 3 filtered runs on the same code (`99-integration.md`, Findings) — `third_node` 2/2, `compose` 3/3, `enqueue` 8/8 (`L12-merge-3.log`). No stalls; the agent was dropped once by the gateway (ECONNRESET, while reading) and resumed with its context. H15's wall-clock test `commit_chunks_is_linear_on_4000_venus_shaped_items` passed under the machine's load (its paragraph's numbers do not change). The document lines (scale.md's write path: items by value, the clones that stay and why, `Body`'s cached byte length and its estimator; the read path: `read_set` returning JSON, `result_to_json`, `read_layout`'s text) are for the last wave.

`link::query_json` formats each result with `value.to_string()` to compare with `"NONE"`, then clones the `Value` for `from_value`; `entries_from_log` clones the row array again; the router converts the `Value` back to a `String` and venus-graph parses it again. On the layout side `commit_chunks`, `push_item`, `push_manifest`, `group_items`, `apply_in_order`, `drain_queue`, `pack_items`, and `Body::append` each clone item bodies, and `item_bytes` measures an item by serialising it to JSON. **Fix:** test `matches!(value, Value::None)` before formatting and convert by value; iterate `&rows`; return `serde_json::Value` from `Router::read_set`; pass items by value (`Vec<Item>` through `commit_chunks`, `group_items`, `pack_items`, `shard_body`) and cache the byte length in `Body` with a no-alloc estimator. Extends [H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item).

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L4.

---

## L13. Small Postgres, SQL, and polling costs

**Severity:** Low. **Kind:** Performance. **When:** Live. **Status:** 🔴 Open. D17 is taken. The `fence_read_set` bullet follows [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies); the other nine bullets do not wait. [Back to summary](#issues)

- Every function in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs) opens its own `PgPool::connect` and never closes it; `serve` also opens one per call to `wiki_layout`.
- `store::layout_sets` filters with `left(set_id, length($1)) = $1`, which is not index-friendly; a `set_id >= $1 AND set_id < $1 || '{'` range (or a `db_id` column) uses the primary key. (`wiki_layout` / `copy_pairs` in Venus use `LIKE` with unescaped `%`/`_`: [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards), [L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated).)
- No index on `repl_copy(node_id)`: the monitor's per-tick `node_database` and `drained_nodes` scan the table, and `live_database` in every snapshot does too. `monitor::tick` runs `drained_nodes`, `load_nodes` and `node_database` per node every second (eight queries per second with six nodes). Fix: `CREATE INDEX IF NOT EXISTS repl_copy_node ON repl_copy (node_id)`, one query per tick for all nodes, and cache `node_database` per snapshot.
- `store::migrate` re-runs `DROP CONSTRAINT … ADD CONSTRAINT` at every `Cluster::connect` under an `ACCESS EXCLUSIVE` lock. Fix: add a constraint only when missing.
- `Writer::catch_up_copy` polls `is_catching` every 20 ms for the length of a catch-up; the pump wakes every 200 ms to inspect an empty queue; `wait_through` sleeps 50 ms; `probe`/`sweep`/`place` are fixed-cadence sleeps. Fix: store the running job's `done_rx` in `CopyRt`; a `Notify` for the pump.
- `link::tls_config` reads and parses the CA file and builds a `ClientConfig` on every dial, with blocking `std::fs` on the runtime. Fix: build it once per `Cluster`.
- `Layout::read` walks shards serially with the full timeout each (the router's `read_layout` is parallel; not used by `serve`); `Layout::open` attaches and ensures every shard set serially; `probe_set` with `commit_trimmed > 0` re-reads set and copies from Postgres and TCP-probes each copy for every shard on every tick. Fix: `JoinSet` for `read_shard`; `buffer_unordered(8)` for attach; consult the remembered cursors before the live read.
- `search_sql` projects two `type::thing(...)` lookups per matched row before `LIMIT`, and `hydrate` overwrites both fields anyway; a hydrate that answers `behind` is treated as "no graph copy answered" and the hits are marked `unverified`. Fix: drop the two projections and batch-read `page` rows only in the `unverified` path; propagate `behind` as an error ([M14](#m14-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over)).
- `store::pool_health` groups over every set of a pool on every call; it is called per health check, not per read, so this is minor.
- The quorum wait polls every 20 ms: `Writer::fence_read_set` sleeps 20 ms on every pass, so while graph nodes are down (TCP `ECONNREFUSED` returns in under 1 ms) each waiting workspace claim attempts about 50 WebSocket dials per second per down node for the entire outage, churning sockets, logs, and CPU ([H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)). Fix: exponential backoff in `fence_read_set` when `!moved` (20 ms doubling up to `probe`, 1 s), reset whenever a copy moves or confirms; the worst-case recovery latency after a second node returns rises from 20 ms to at most 1 s while dial traffic drops 50×. This bullet lands after H20. The back-off does not turn a timed-out read into an empty answer, and it does not let the claim conclude `restarted` while that read is still outstanding (D17).

**Merges:** scale-audit L5; scale-audit-skilled L7; scale-audit-v2 L7 (the monitor-tick and cadence bullets) and L8 (the `Layout::read` bullet); graph-copies-review L2.

---

## L14. A refill reads every `_layout_item` row with its body

**Severity:** Low. **Role:** Performance. **When:** Latent (a large wiki: any shard refill, or a split that fills c new sets). **Status:** 🟢 Done (2026-12-18, commit `83913215` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-18, commit `83913215`).** Functions: `ItemPages::next` (`layout.rs`) pages ids only — `SELECT <string> id AS id FROM _layout_item:{key}.. LIMIT {batch}`, `Option<Vec<i64>>`, the same key cursor so a row is still paged once while commits are written; the new `ItemPages::bodies(keys)` reads the held keys' rows by key — `SELECT item, tag, rids, body, commit, <string> id AS id FROM _layout_item:k1, _layout_item:k2, …`, one statement per page on the same maintenance socket, with the row parsing moved into it unchanged (body parse, reserved-table check, `check_rids`); `Inner::build_copy` takes an id page, keeps the keys `fill.holds(key)` accepts, skips the page when none, fetches their bodies, then as before (each page's bodies are written before the next id page is read — review L5 holds). One fault-only hook, `Cluster::note_refill_body` / `Cluster::refill_body_keys` (`cluster.rs`), because `take_maint_sql` records `maint_raw` text only and nothing recorded what a statement returned. Test added: `crates/surrealastic/tests/recover.rs::a_refill_reads_only_the_shards_item_bodies` — 20 000 `_layout_item` rows with 2 KB bodies on the commit set, refill of shard 1: 10 000 rows on each copy of shard 1, none on shard 0, and no `body` read for an even key, one for every odd key. Before the change (hook only): `the refill of shard 1 read the body of 20000 even keys, e.g. [0, 2, 4, 6, 8, 10, 12, 14]` (`07-fixes/logs/L14-regression-1.log`); after: ok (`L14-regression-2.log`). Commit `bf364210` (rebased cleanly over H18), merged `83913215`. After the merge on the base: unit 122 + 25 + 6, 122 (fault), 14 venus-graph (`L14-merge-1.log`); whole `recover` 114/114, `layout_live` 70/70, `live` 18/18, `query` 1/1 in one pass (`L14-merge-2.log`). No stalls. Not measured: the refill's time or bytes (not asked). Behaviour note: a malformed `_layout_item.body` (H3) now stops only the refill of a shard that holds that key. The document lines (scale.md — item table; recover.md step 8 and its test table) are for the last wave.

`ItemPages::next` pages `SELECT item, tag, rids, body, commit … FROM _layout_item:{key}.. LIMIT 500` and `build_copy` keeps `fill.holds(key)`. For a 32 → 64 split each of the 32 new sets pulls the full item table, bodies included, to keep one sixty-fourth. **Fix:** a two-phase read: page `SELECT VALUE id FROM _layout_item` only, pick this shard's keys, then fetch bodies for those keys in batches; read through the maintenance socket. **Test:** seed 20k `_layout_item` rows with 2 KB bodies, refill shard 1; under `fault` no statement may return a `body` for an even key.

**Source:** [scale-audit-skilled](./scale-audit-skilled.md) L6.

---

## L15. Design rules with no code, and `journal.rs` with no design

**Severity:** Low. **Kind:** Design. **When:** Live (planned steps); Latent (journal adoption). **Status:** 🔴 Open. [Back to summary](#issues)

The split trigger (2 GB, 500k headings, p95), the split and epoch rebuild, nightly backups, the log archive, and the trim of graph logs are plan steps 14–15 and absent; `Config` carries `p95_target`, `backup_at`, and `archive_url` unused, and nothing writes `shard_count_next`. The unbounded graph log is what makes the whole-log reads ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point)) scale with history. [recover.md step 6](./recover.md#6-journal-storage) measured the segment journal; today only `journal_bench` uses it. `journal.rs` (a writer-local segment log) contradicts "the writer process holds no data" and should be removed or feature-gated until that step decides. If it is adopted: a record carries a magic word and lengths but no checksum, so a bit flip inside a body is replayed as a valid entry; `append` fsyncs per record (correct, and the reason to measure); `decode` bounds every length against the buffer (rechecked: no over-read).

**Fix.** Mark the rules as planned steps in scale.md; gate `journal.rs`; add a CRC32C over the record before adoption; decide in recover.md step 6 whether the module is kept.

**Merges:** scale-audit-skilled L8; scale-audit L7.

---

## L16. `remove_copy` drops the lane while catch-up is in flight

**Severity:** Low. **When:** Live. **Status:** 🟢 Done (2026-12-19, commit `714f3026` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `714f3026`).** Functions: `CopyRt.cancelled: Arc<AtomicBool>` (`writer.rs`, per copy, false at its three constructions); `Writer::remove_copy` sets it before the copy leaves `set.copies` (and its lane sender drops); `CatchUp.cancelled`, cloned from the copy in `Mover::start` and `Mover::rebuild`; `LaneCopy::catch_up` checks it at the job's start, at the top of each batch and of each byte-window, and ends with `CATCH_UP_CANCELLED` (`catch-up cancelled: copy removed from the set`) as a stopped job does; `LaneCopy::snapshot` checks it after the `L0` hold point, before the export; `Mover::finish`'s `Err` arm records a backoff only for a copy still on the set. One fault-only hook, `Writer::force_removed`. Test added: `crates/surrealastic/tests/recover.rs::a_removed_copy_stops_its_catch_up_at_the_next_batch` — before the change: `left: [(2, 501), (502, 1001), (1002, 1201)]` against `right: [(2, 501)]`, the job returning `Ok(())` (it read the whole backlog and brought the removed copy to the head; `07-fixes/logs/L16-regression-1.log`); after: ok (`L16-regression-2`, `-3`). Commit `95fe5e08` (rebased cleanly over QG), merged `714f3026`. After the merge on the base: unit 122 + 25 + 6, 122 (fault), 16 venus-graph (`L16-merge-1.log`); the first live chain (`L16-merge-2.log`) stopped at one harness setup flake — `a_joining_copy_starts_from_a_snapshot`'s `graph_up()` saw `venus-surreal-graph-1` unhealthy a second after another test's `docker start` — re-run filtered 1/1 (`L16-merge-3.log`), then whole `recover` 117/117, `live` 18/18, `query` 1/1, `layout_live` 70/70, `graph_copies` 4/4 (serial) in one pass (`L16-merge-4.log`). No stalls. Not asserted: the `finish` backoff guard (`Writer::in_backoff` is `pub(crate)`; read from the code). Granularity: the cancel is checked at batch and byte-window boundaries, not per entry — a removal mid-batch still sends the rest of that window (at most `REPL_CATCHUP_BATCH` entries), as a stopped job does. The document line (scale.md — replacement and join, or recover.md step 12) is for the last wave.

**Where:** `Writer::remove_copy` and `Mover::finish` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `place_set` removes the `repl_copy` row first, then calls `writer.remove_copy(set_id, node)`, which removes `CopyRt` from `set.copies` and drops its channel sender `tx`.
2. If a catch-up job was already running on that lane, it finishes its current batch (the lane task owns `rx`, not `tx`) and runs `Mover::finish`.
3. `finish` finds no `CopyRt` in `set.copies` (so `revive = false`, harmless), calls `clear_backoff`, and if `reached >= to` calls `retain_scheduled` (harmless, since the removed copy is already gone from `set.copies`).
4. Between `remove_copy_row` and `writer.remove_copy`, a concurrent `retain` still sees the removed copy's `applied` in `set.copies`, which can only hold the trim floor conservatively lower (safe).

**Fix.**

1. Optionally cancel the in-flight catch-up job when `remove_copy` is called (via a per-copy `AtomicBool` cancel flag checked alongside `job.stopped` and `job.down`), so a removed copy stops transferring batches immediately instead of wasting bandwidth until the job ends.

**Trade-offs.** Small; saves wasted work when a copy is removed mid-catch-up.

**Source:** [third-node-issues](./third-node-issues.md) L1.

---

## L17. `drained_nodes` marks an empty `draining` node `removed` on the first tick

**Severity:** Low. **When:** Live. **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `monitor::tick` in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs); `store::drained_nodes` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. At the top of every monitor tick, `drained_nodes` finds every `repl_node` with `state = 'draining'` and `NOT EXISTS (SELECT 1 FROM repl_copy WHERE node_id = n.node_id)` and immediately flips it to `removed`.
2. If an operator calls `drain_node` on a freshly joined node before any writer's placement has assigned copies to it (or on a node whose pool currently has no sets), it flips straight to `removed` within one probe tick (1 s).
3. This matches the plan ("When the node holds nothing, its state becomes `removed`"), and `removed` is final — worth noting so operators do not use `drain_node` expecting a pause state on an empty node.

**Fix.**

1. None required in code unless a grace period is desired; document in [README.md](./README.md#running-venus-graph-serve) that `drain_node` on an empty node transitions immediately to `removed` on the next monitor tick.

**Trade-offs.** None.

**Source:** [third-node-issues](./third-node-issues.md) L2.

---

## L18. `NodeState::parse` silently maps unknown text to `Down`

**Severity:** Low. **When:** Latent (schema drift or manual DB edit). **Status:** 🟢 Done (2026-12-13, commit `5157d16f` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-13, commit `5157d16f`).** Changed `crates/surrealastic/src/place.rs` (`NodeState::parse` delegates to `parse_checked`, matches `"down"` explicitly, and logs a warning to stderr on any unrecognized `repl_node.state` string before falling back to `NodeState::Down`). Added unit test `place::tests::node_state_parse_distinguishes_down_from_unknown` (before: failed; after: ok). Base unit tests (`logs/L18-merge-1.log`: 106 surrealastic + 25 layout + 6 pure + 12 venus-graph) and base live sweep (`logs/sweep-2.log`, `logs/sweep-3.log`: whole `recover` 103/103, `live` 17/17, `query` 1/1, `layout_live` 61/61) passed.

**Where:** `NodeState::parse` in [place.rs](../../../../crates/surrealastic/src/place.rs).

**Flow.**

1. `NodeState::parse` maps `"up"`, `"suspect"`, `"draining"`, `"removed"`, and `_ => NodeState::Down`.
2. An unexpected state value (e.g., from a future migration run against an older binary) is silently treated as `Down`: kept in rendezvous membership, never placed on for replacements, and never logged.

**Fix.**

1. Match `"down"` explicitly and log a warning (`eprintln!`) on any unrecognized state string before falling back to `NodeState::Down`.

**Trade-offs.** None.

**Source:** [third-node-issues](./third-node-issues.md) L3.

---

## L19. `probe_node` reads one arbitrary database and treats "does not exist" as healthy

**Severity:** Low. **When:** Live. **Status:** 🟢 Done (2026-12-19, commit `092cdc93` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-19, commit `092cdc93`).** Functions: `store::node_database` (`store.rs`) — `ORDER BY (c.state <> 'in_sync'), c.set_id`: an `in_sync` copy's database whenever the node has one, else the copy first in `set_id` order (the SELECT, the `COALESCE` and the tie-break unchanged); `monitor.rs` untouched — "does not exist" still counts as healthy, but it now hides no live database from the probe. Test added: `crates/surrealastic/tests/recover.rs::probe_reads_an_in_sync_copy_not_a_missing_database` — a `joining` copy without a database ahead of an ensured `in_sync` copy on a node row of the test's own, one `Monitor` round, the fault kit's `db_reads` naming the database the probe read — before the change: `the probe read l19_missing_… 48 times and never l19_live_…` (`07-fixes/logs/L19-regression-1.log`); after: ok (`L19-regression-2`). Commit `06248e2e` (rebased cleanly over QR, M23 and M2F), merged `092cdc93`. After the merge on the base: unit 127 + 25 + 6, 127 (fault), 16 venus-graph (`L19-merge-1.log`); whole `recover` 121/121, `live` 18/18, `query` 1/1, `graph_copies` 4/4, `layout_live` 70/70 in one pass (`L19-merge-2.log`); `monitor_live` (`L19-merge-3.log`) red at its baseline line `monitor.rs:229`, the base's own `down_for` race. No stalls; two drops (ECONNRESET, a timeout during the 5-hour outage) resumed with the agent's context. One whole-run failure of its own test on the way, fixed in the test: on a node row shared with an earlier test the probe rightly read an `in_sync` copy that test left, so the test now has its own node row. Not done: the direct `node_database` assertion is unreachable from an integration test (`store` private), so the live form through the probe is the regression test. The document line (scale.md — failure detection, probe row) is for the last wave.

**Where:** `monitor::probe_node` in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs); `store::node_database` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Flow.**

1. `store::node_database` picks `ORDER BY c.set_id LIMIT 1` — whichever copy sorts alphabetically first on that node.
2. In `probe_node`, if querying `_repl:state` on that database returns an error containing `"does not exist"`, `probe_node` treats the probe as **good** (intended for brand-new copies whose database has not been created yet).
3. If the alphabetically first copy on a node is mid-removal, freshly joined without its database, or lost its database on disk while `/health` still returns 200, the monitor only ever checks that one missing database and counts it healthy instead of probing an `in_sync` copy on that node.

**Fix.**

1. Prefer an `in_sync` copy in `store::node_database` (`ORDER BY (c.state <> 'in_sync'), c.set_id LIMIT 1`) so the monitor probes a live database whenever one exists on the node.

**Trade-offs.** One extra sort key on a tiny per-node set of rows; better probe signal during joins and removals.

**Source:** [third-node-issues](./third-node-issues.md) L4.

---

## L20. Test coverage gaps in `compose`, `third_node`, and `graph_copies`

**Severity:** Low. **Kind:** Test coverage. **When:** Live. **Status:** 🟢 Done (2026-12-21, commit `03aac58f` on `sg-search-cluster`). [Back to summary](#issues)

**Actual (2026-12-21, commit `03aac58f`).** Test-only; three files, +1254/−90. `crates/venus-graph/tests/compose.rs`: a `SERVICES` table of the six SurrealDB services of profile `graph` (`surreal-graph`, `surreal-graph-1`, `surreal-graph-2`, `surreal-search-0/1/2`); `profile_off` reads `compose --profile graph config --format json` and asserts, per service and its `-init`: profile `graph`, one `127.0.0.1:{port}->8000` publish, one `{volume}->/data` mount, `mem_limit` 1g, cache `64MB`, no user override, the `-init` on the same profile and volume with `network_mode none`, no ports, CHOWN only, `depends_on`; six distinct volumes; the default profile lists none of the twelve. `three_processes` covers six (healthy, 1g, user 65532, `-init` Exited 0); `six_distinct_volumes` new (a :28734 row survives a recreate of :28735). `crates/venus-graph/tests/third_node.rs`: five steps appended to `third_node_live` (they cannot run before it: `repl_node` is shared and the test asserts the joined id is "3") — `join_removed_machine` (the machine removed while `draining` joins under the next id), `stray_joining_copy_is_removed` (M20: the stray `joining` copy off the stopped node goes once the node is `up` while its home is still `lagging`), `stopped_writer_placement_is_a_no_op` (C3: after a second writer with placement off takes the lease, `remove_copy_row` under the first's holder and fence is false; a node down past the delay adds no `joining` row and removes no row), `rejoin_without_wipe` (Flow 2: a machine removed while down, started and re-joined with no wipe — its new copies never serve a built database of the old id, the stale databases stay, every set settles, search answers), `drain_below_copies_zones` (H17: two homes drained in one statement keep their `in_sync` copies with one zone left — "keeping copy on {node} (draining): only 1 of 2 wanted copies in_sync (too few zones)" — and `remove_node` is the force path). `crates/venus-graph/tests/graph_copies.rs`: `Env.layout` is `Option<Arc<Layout>>` and the seven `unsafe { &*(… as *const Layout) }` casts are `Arc` clones (7 → 0); `takeover_misses_node_0_while_joining_copies_are_empty` (C2 with :28730 slow: a claim that misses :28730's state read while only empty `joining` copies answer — the write while :28730 is silent is refused `unseen copy` and nothing reaches the joining copies; once it answers the write takes lsn 6, 4 and 5 are filled from 0, no lost), `unacked_tip_propagates_on_takeover` (an entry on :28730 alone under the old writer is the majority reference's tip at the claim; the claim fills 4 and 5 to it before returning, the next write is head + 2, one body on the three copies, no lost); `no_lost_ack` reads `page`, `heading`, `mention` and the `contains`/`mentions` edges back on the three copies; `fresh_read` from all three copies when all are up (forty `min_lsn` reads, each copy serves some); `divergent` never from the failed copy. **Proof** (a test-only unit pins merged fixes, so "red before" is an inverted assertion or a defeated condition, one log each): `compose.rs::profile_off` inverted by a temporary `0.0.0.0:28734:8000` edit of `docker-compose.yml` — red at `compose.rs:133` `surreal-graph-1 host publish: left "0.0.0.0" right "127.0.0.1"` (`07-fixes/logs/L20-regression-1.log`); M20 inverted — red at `third_node.rs:464`; C3 inverted — red at `:575`; the re-join inverted — red at `:842`; H17 inverted — red at `:694`; the C2 miss inverted (expect lsn 1) — red at `graph_copies.rs:1811`; the unacked tip inverted — red at `:1025`; `no_lost_ack` inverted — red at `:859`; `fresh_read` inverted — red at `:751`; `divergent` inverted — red at `:1161` (`L20-regression-2..12.log`); the plain pins (`three_processes`, `six_distinct_volumes`, `join_removed_machine`) have no defeating form. Whole suites on the committed tree: `compose` 4/4, `third_node` 2/2, `graph_copies` 5/5 twice (order independence). Commit `450a8db5` (rebased cleanly over M16 → `199b7c32`), merged ``03aac58f``. After the merge on the base: unit 19 venus-graph (`L20-merge-1.log`); whole `compose` 4/4 (`L20-merge-2.log`); `third_node` — `third_node_live` failed once at its own new H17 step on the first base run (`third_node.rs:734` "H17: search:third11747:1:1 runs on [\"5\"]", 1 copy instead of 2; the stopped-machine scenario then left the two graph-node containers removed — brought back by hand, `restore.sh` taught to restore a removed service) and passed on the one re-run (`L20-merge-3.log`, 1/1, 100 s): **flaky** — 4 passes in 5 runs, the new step's wait after the drain is to harden in a follow-up; `graph_copies` 5/5 twice, serial (`L20-merge-4.log`). Gates: fmt 92 = the base (no hunk changes a line L20 added); clippy 223 = the base. Not done, recorded: `surrealastic::add_joining_copy` is not exported under `fault`, so C3's store-level pin covers `remove_copy_row` only; M20, H17, C3's lease predicate and the head election have no defeating hook, so those are inverted-assertion proofs. **Found, not changed (production, for a new issue):** L20's probe (`L20-probe-2.log`) showed C2's case 1 reachable through the D14 `ack 1` window — on a 3-copy set with two empty `joining` rows a claim that misses :28730's state read (slower than `PROBE_DIAL`) elects head 0 as `restarted`; the empties' catch-up jobs return at once (`applied 0 >= job.to 0`, writer.rs:7603) and mark them `in_sync` at (0, 0), `promote_ack` raises `ack` to 2 on them; a write started `down` (3 s) or more after the claim while :28730 is still silent hits `admit_unseen`'s escape (writer.rs:2165–2211: the `in_sync` empties count as "another target"), :28730 is left out and the set restarts at lsn 1 on the two empties while :28730 still holds lsn 1..=5 — the acknowledged history would be discarded as `divergent` when it answers; the same claim moves the epoch on two empty answers (H18's finding 1, now reproduced by a second probe); and a `joining` shard copy can be filled without a snapshot build and serve the set's own database name, which on a no-wipe re-join is the name the old id may have served (harmless when the histories agree). The document lines (plan.md step 12's and step 13's test tables: the new steps' rows) are for the last wave.

**Where:** [plan.md step 12](./plan.md#12-step-third-node) and [step 13](./plan.md#13-step-graph-copies) (Exit 1). Code: [compose.rs](../../../../crates/venus-graph/tests/compose.rs), [third_node.rs](../../../../crates/venus-graph/tests/third_node.rs), [graph_copies.rs](../../../../crates/venus-graph/tests/graph_copies.rs).

**Flow.**

1. `compose.rs` checks only three SurrealDB services (`surreal-graph`, `surreal-search-0`, `surreal-search-1`). `surreal-search-2` (`:28733`), `surreal-graph-1` (`:28734`), `surreal-graph-2` (`:28735`), and their `-init` services are not asserted for loopback-only publish, own and distinct volumes, the 1 GB cap, the `64MB` cache, user 65532, or profile isolation.
2. `third_node.rs` does not test: a stopped writer's placement not adding or removing copies after lease loss ([C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)); a `joining` copy on a node that drops out of `wanted` before reaching `in_sync` being garbage-collected ([M20](#m20-unwanted-joining-rows-are-never-garbage-collected)); draining when fewer than `copies` zones remain ([H17](#h17-draining-below-copies-zones-silently-shrinks-redundancy)). `no_id_reuse` calls `wipe_search` by hand before `join_node` to simulate a new disk; it does not prove what happens if an operator re-joins a machine without wiping stale databases first (or that stale databases from the old `node_id` do not interfere).
3. `graph_copies.rs` `no_lost_ack` verifies only `_repl_log` tags (`tag_at`), not that actual graph data (`page`, `heading`, `mention`, and `TYPE RELATION` edges `contains`/`mentions`, whose import errors `http.rs` now ignores) survived the snapshot import on `:28734`. No scenario tests a takeover propagating an unacked entry that **is** the tip of the majority reference before issuing a new lsn, a takeover while `GRAPH_COPIES=3` joining copies are still empty (would have caught [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)), or `fresh_read` against a divergent copy or from all 3 copies when all are up.
4. `graph_copies.rs` casts `&Layout` to `&'static Layout` via `unsafe` after dropping a `tokio::sync::MutexGuard` in `majority_ack` and `divergent`. It is sound today only because nothing mutates `env.layout` until the spawned task finishes or is aborted; a panic before `abort()` would be UB.

**Fix.** Extend `compose.rs` to assert all six SurrealDB services under profile `graph`; add focused tests for C3 (stopped writer placement is a no-op), M22 (aborted `joining` copy is removed), H17 (drain below `copies` zones), C2 (takeover while nodes 4 and 5 are empty/`joining` and node 0 is slow/`down`), and unacked reference-tip propagation on a 3-copy graph set; in `no_lost_ack`, query `page`, `heading`, and `->contains->heading` on all three graph copies after rebuild; store `Option<Arc<Layout>>` in `Env.layout` and remove the `unsafe` casts.

**Trade-offs.** Adds a few seconds to the live suite; pins the high-severity fixes and catches real regressions in snapshot import and takeover.

**Merges:** third-node-issues L6; graph-copies-review L3.

---

## L21. `reallocate_delay` can start late when `LISTEN repl_map` is blocked

**Severity:** Low. **When:** Latent (requires Postgres `LISTEN` connection down or blocked while `REPL_MAP_RELOAD_MS` is at its 30 s default). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Layout::open` (`place` task) and `Inner::apply_nodes` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `run_map_watch` in [cluster.rs](../../../../crates/surrealastic/src/cluster.rs).

**Flow.**

1. The `place` task only runs on the probe timer when `down_since` is non-empty (`if timed && !anyone_down { continue; }`).
2. `down_since` is populated only by `apply_nodes` when `run_map_watch` publishes a `NodeSnap` (on `NOTIFY repl_map` or every `REPL_MAP_RELOAD_MS`, 30 s).
3. If the `LISTEN` connection drops right before a node goes `down`, `down_since` stays empty until the listener reconnects or the 30 s reload fires. Once it does, `age` is read from Postgres's `state_at` (so the delay itself is not restarted), meaning the worst-case delay in noticing `down` is bounded by `min(reconnect_backoff, REPL_MAP_RELOAD_MS)`.

**Fix.**

1. None strictly needed — `state_at` ensures the timer does not reset, and reconnect backoff starts at 250 ms. Documenting that `REPL_MAP_RELOAD_MS` bounds fallback detection when `LISTEN` is unavailable is enough.

**Trade-offs.** Polling `repl_node` every probe tick when no node is down would waste Postgres queries to save a rare reconnect race.

**Source:** [third-node-issues](./third-node-issues.md) L7.

---

## L22. `implied_element_field` tolerates `in` and `out` for every table

**Severity:** Low. **When:** Latent (if any non-relation table defines a field named `in` or `out`). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `implied_element_field` and `import_failed` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. SurrealDB v2.7's `/export` emits `DEFINE FIELD in` and `DEFINE FIELD out` on `TYPE RELATION` tables even though `DEFINE TABLE ... TYPE RELATION` already creates them, causing `/import` to return `"The field 'in' already exists"` / `"The field 'out' already exists"`.
2. `implied_element_field` ignores `"The field 'in' already exists"` and `"The field 'out' already exists"` unconditionally, regardless of which statement failed.
3. If an import ever runs into a non-empty database or a schema conflict on a regular table field named `in` or `out`, that error is silently ignored.

**Fix.**

1. Keep the tolerance, and tighten it only if needed by inspecting the export statements (or stripping duplicate implied `DEFINE FIELD in/out ON <relation_table>` lines during export/import, or matching SurrealDB's behavior per version in a test). Also ensure the import target is always a freshly created empty database (already true in `LaneCopy::snapshot`).

**Trade-offs.** On a freshly created empty database, the practical risk is low; documenting the assumption and testing relation-table row survival (L20) is sufficient unless non-relation tables add `in`/`out` fields.

**Source:** [graph-copies-review](./graph-copies-review.md) L4.

---

## H20. A claim that misses the only data-holding copy's read restarts an `ack` 1 set on its empty `joining` copies

**Severity:** High. **Role:** Architect. **Kind:** Data loss. **When:** Live (a 3-copy set at `ack` 1 with two empty `joining` rows, and the data-holding copy's state read over `PROBE_DIAL`). **Status:** 🔴 Open. This is the task that covers [R-D1](./scale-audit-refindings1.md#r-d1), taken as option 3 and recorded here as [D17](#d17-what-a-claim-does-when-the-only-data-holding-copys-state-read-is-missed-while-empty-joining-copies-answer). [Back to summary](#issues)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) and [replica sets and policy](../scale.md#replica-sets-and-policy). Code: `Writer::load_set`, `fence_read_set`, `admit_unseen`, `LaneCopy::catch_up` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `promote_ack` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** The acknowledged history of an `ack` 1 set can be discarded as `divergent` when the silent copy answers.

**Flow.**

1. A 3-copy set is at `ack` 1. Nodes 4 and 5 are empty `joining` rows. Node 0 holds lsn 1..=5.
2. A claim's state read of node 0 takes longer than `PROBE_DIAL`. After `STATE_MISS` misses the claim treats node 0 as unreachable. The two empty answers make the claim conclude `restarted` at head 0.
3. Catch-up returns at `applied 0 >= job.to 0` and marks the empties `in_sync`. `promote_ack` raises `ack` to 2.
4. A write started `REPL_DOWN_MS` or more after the claim hits `admit_unseen`. The `in_sync` empties count as another target, node 0 is left out, and the write lands at lsn 1 on the empties.

**Fix.** Follows R-D1 option 3, recorded as [D17](#d17-what-a-claim-does-when-the-only-data-holding-copys-state-read-is-missed-while-empty-joining-copies-answer), taken 2026-12-21. Both halves.

1. **An empty copy is not a member until a fill gave it rows.** A catch-up that returns at `applied 0` with the head still 0 leaves the copy `joining`. `promote_ack` and `admit_unseen` count only a copy that is `in_sync` above lsn 0 and holds a `_repl:state` row. A fresh all-empty set stays `joining` until its first write, and an all-empty claim's restart stays valid for a set with no history.
2. **A claim does not conclude `restarted` while a live member's read timed out.** In `fence_read_set`, a read that timed out is told from an answered-empty read, the distinction H9R's `quorum_reached` already makes. The claim waits for the data-holding node instead of electing head 0 from the empty `joining` answers. Once that node has been down for `REPL_DOWN_MS` and every remaining answer is empty, the restart stays the D8 case.
3. Re-read the merged units R-D1 listed, and amend only the edge this decision changes: H9R's `fence_read_set`, H18's `promote_ack`, and L20's later-write case. Leave C2, H9, M20, L6, and M25 as merged.
4. **Test:** H18's kept regression (`git show e9a2ee4c:crates/venus-graph/tests/graph_copies.rs`, the `hold_state` variant) and L20's later write, started `down` or more after the claim. Node 0 still holds lsn 1..=5, the empties are not `in_sync` at 0, and a claim whose data-holding read only timed out does not elect head 0.

**Trade-offs.** A fresh all-empty set stays `joining` until its first write. A data node that is really down waits until `REPL_DOWN_MS` instead of restarting on the first missed read. L13's `fence_read_set` back-off lands after this unit, and that back-off does not turn a timed-out read into an empty answer.

**Decision:** [D17](#d17-what-a-claim-does-when-the-only-data-holding-copys-state-read-is-missed-while-empty-joining-copies-answer), which is R-D1 of [scale-audit-refindings1](./scale-audit-refindings1.md#r-d1).

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF1, decision R-D1.

---

## M26. `rederive_reachable` still takes the raw maximum of whichever copies answer

**Severity:** Medium. **Role:** Architect. **Kind:** Authority. **When:** Live, rare (a catch-up whose source vanished mid-job, then `replay_tail`). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Mover::rederive_reachable` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** Whichever copies answer define the head, with no quorum and no state exclusion. M25 fixed the same shape in `rederive_head` only.

**Flow.**

1. A catch-up's source vanishes mid-job.
2. `rederive_reachable` takes the raw maximum of the copies that answer.

**Fix.**

1. Apply the rule M25 gave `rederive_head`: a quorum of member answers, the claim's election, and a disagreeing extra tail failed and repaired.
2. **Test:** a rederive whose answering copies disagree on the tip leaves the head untouched when the quorum is short, and fails the disagreeing extra tail when the quorum is met.

**Trade-offs.** One more quorum read on a path that runs only when a catch-up source vanished.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF2.

---

## M27. A shard waiting in `rebuild_waiting` is not a health signal

**Severity:** Medium. **Role:** Architect. **Kind:** Availability. **When:** Live (a shard whose queue could not be rebuilt). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Layout::open`'s `rebuild_queue`, `rebuild_waiting`, `probe_set`, `pool_health` in [layout.rs](../../../../crates/surrealastic/src/layout.rs). [scale.md — health](../scale.md#failure-detection).

**Affects.** The shard answers `behind`. The condition is in the log and in a fault-only hook, not as yellow health with a reason.

**Flow.**

1. A slow commit copy at open, or a malformed `_layout_commit` entry, fails every rebuild retry.
2. The shard waits and answers `behind`. Health stays as it was.

**Fix.** Follows [D20](#d20-when-a-shard-waits-in-rebuild_waiting-what-health-does-the-set-report), taken 2026-12-23.

1. Report a shard in `rebuild_waiting` as yellow health with the reason, as a parked shard is. `pool_health` cannot see the in-memory wait: the layout writes a reason the health read can count, the way a parked commit writes `parked`.
2. Clear the reason when the rebuild lands.
3. **Test:** a shard whose queue rebuild cannot finish reads yellow with the reason; after the rebuild lands, health returns to what the copy counts give.

**Trade-offs.** Health gains a reason the probe must clear when the rebuild lands.

**Decision:** [D20](#d20-when-a-shard-waits-in-rebuild_waiting-what-health-does-the-set-report).

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF3. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## M28. `admit_unseen` never admits an unseen copy behind the head

**Severity:** Medium. **Role:** Architect. **Kind:** Correctness. **When:** Latent (a copy unseen at the claim and behind the head). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `admit_unseen`, `Mover::start` in [writer.rs](../../../../crates/surrealastic/src/writer.rs). [scale.md — writer takeover](../scale.md#writer-takeover) step 2 (unseen).

**Affects.** A copy unseen at the claim and behind the head is never admitted by `admit_unseen`. Its fill depends on another path. Confirmed on 2026-12-23: `admit_unseen` calls `catch_up_copy` while the node is still in `set.unseen`, and `Mover::start` bails `unseen copy`.

**Flow.**

1. A copy unseen at the claim answers behind the head.
2. `admit_unseen` asks `catch_up_copy` to fill it.
3. `Mover::start` bails `unseen copy`, because `unseen` is cleared only after that loop.

**Fix.**

1. Once an unseen copy has answered, take it out of `unseen` before `catch_up_copy` starts its job.
2. Admit a copy that answers behind the head on the same path that admits one at the head: catch it up from the reference.
3. **Test:** a copy unseen at the claim that answers behind the head is caught up, and the next write is issued.

**Trade-offs.** The admission rule gains the behind case.

**Decision:** none. The fix restores the unseen rule: no new lsn until the copy answers, then it is admitted.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF4. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## M29. `Layout::drop` leaves spawned lanes detached

**Severity:** Medium. **Role:** Architect. **Kind:** Availability. **When:** Latent (a layout dropped while its lanes run). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Layout::drop` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Writer::drop`, `spawn_lane` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** `Layout::drop` now sets stop and aborts the layout's own tasks. Writer lanes are `spawn_lane` tasks, not in `Layout.tasks`. `Writer::drop` sets `stopped` and aborts renew. A lane ends when its channel closes, after the job in hand. A copy that turns `lagging` between a read's return and the gate is skipped as a target: that skip is the write path, because a lagging copy gets no live entries.

**Flow.**

1. The layout is dropped. The layout's tasks abort. A writer lane keeps the job in hand until that job ends.
2. A copy that turns `lagging` after a read and before the gate is skipped. The write path already withholds live entries from a lagging copy.

**Fix.**

1. A dropped layout ends the writer lanes it started: the lane observes `stopped` and ends the job in hand, as catch-up already does between batches.
2. Leave the lagging skip at the gate. Do not send a live entry to a copy that turned `lagging`.
3. **Test:** dropping a layout while a lane holds a job ends that job; a copy marked `lagging` after a read is not a write target.

**Trade-offs.** The job in hand ends instead of running to its timeout.

**Decision:** none. The drop restores D10: the layout stops with a fenced writer. The lagging skip is the written write-path rule.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF5. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## M30. A flip's copy whose open-time rebuild failed is `in_sync` on empty rows

**Severity:** Medium. **Role:** Architect. **Kind:** Correctness. **When:** Latent (an epoch flip whose open-time rebuild failed). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Mover::start`'s no-source fallback, `LaneCopy::catch_up` at shard head 0, `place_set`'s restart of a `joining` copy, in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** The copy is `in_sync` on empty rows until the pump's retry. Not a regression: before L6 it was `in_sync` on empty rows the whole time. Confirmed on 2026-12-23: the no-source fallback logs a `replay_tail` error, then returns `(head, Ok(head))`, so `finish` marks the copy `in_sync`.

**Flow.**

1. `Mover::start`'s no-source fallback finishes a shard copy `in_sync` even when `replay_tail` failed.
2. `catch_up` returns `Ok(0)` at shard head 0.
3. Through `place_set`'s restart of a `joining` copy, the flip's copy is `in_sync` on empty rows until the pump retries.

**Fix.**

1. A failed `replay_tail` leaves the copy `joining` or `lagging`. `finish` does not mark it `in_sync`.
2. `in_sync` waits for a successful rebuild.
3. **Test:** a flip whose open-time rebuild failed leaves the copy `joining` or `lagging`, not `in_sync` on empty rows; after a successful retry it is `in_sync`.

**Trade-offs.** A flip whose rebuild failed stays yellow until the retry.

**Decision:** none. A copy a fill did not give rows is not `in_sync`.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF6. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## M31. `Mover::finish` marks a copy `in_sync` before its rederive

**Severity:** Medium. **Role:** Architect. **Kind:** Authority. **When:** Live, rare. **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Mover::finish`, `Mover::rederive_head` in [writer.rs](../../../../crates/surrealastic/src/writer.rs). [scale.md — writer takeover](../scale.md#writer-takeover): a `lagging` copy is never chosen as the reference while a quorum of others answers.

**Affects.** A copy that was `lagging` is no longer left out when the rederive elects. `rederive_head` also still reads the copies of `down` nodes.

**Flow.**

1. `finish` marks the copy `in_sync`.
2. It then calls `rederive_head_boxed`. The `lagging` exclusion does not bite on that path.

**Fix.**

1. Rederive before the copy is marked `in_sync`, so a copy that was `lagging` is still left out while a quorum of others answers.
2. Leave `down` nodes' copies out of that read while the live members are a majority, as the claim does.
3. **Test:** a catch-up that finishes above the head rederives while the copy is still `lagging`; a `down` node's copy does not define the head while the live members are a majority.

**Trade-offs.** The finish path gains the same exclusion the write path already has.

**Decision:** none. The fix restores the lagging-reference rule and M25's read set.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF7. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## M32. Reads and writes on an open socket to a paused node are unbounded

**Severity:** Medium. **Role:** Performance. **Kind:** Async. **When:** Latent (a node paused after the socket is open). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `run_body` in [link.rs](../../../../crates/surrealastic/src/link.rs); a catch-up's `state_of` and `log_sizes`; `LaneCopy::send`'s body phase in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Affects.** A send or a read on an already-open socket to a paused node waits without end. L8 bounded the dial only. The SDK's `query_timeout` does not reach the WebSocket engine. `LaneCopy::send` already bounds the body phase at 8 s.

**Flow.**

1. The socket is already open.
2. The node pauses.
3. The next read or body send waits without a bound.

**Fix.** Follows [D21](#d21-what-bounds-a-send-or-a-read-on-an-already-open-socket), taken 2026-12-23.

1. Bound `run_body`, `state_of`, and `log_sizes` at 8 s, the bound a lane send and a dial already use.
2. A miss at that bound is a transport miss, as a timed-out send is.
3. Record in scale.md that `query_timeout` does not reach the WebSocket engine, and that an open-socket send or read uses this bound.
4. **Test:** a paused node on an already-open socket fails `state_of`, `log_sizes`, and `run_body` at the bound, and the caller treats the miss as transport.

**Trade-offs.** A slow but live node can hit the bound and be treated as a miss.

**Decision:** [D21](#d21-what-bounds-a-send-or-a-read-on-an-already-open-socket).

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF8. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## M33. The compose nodes run without strict mode, and a read of a dropped database answers empty

**Severity:** Medium. **Role:** Architect. **Kind:** Deployment. **When:** Live (the six compose services start without `--strict`). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** [docker-compose.yml](../../../../docker-compose.yml) (the six SurrealDB services); `fail_kind` and `Router::read_set` in [router.rs](../../../../crates/surrealastic/src/router.rs). [scale.md — read path](../scale.md#read-path).

**Affects.** A read of a dropped database answers `[]` when it is unguarded, so the caller sees an empty result instead of a failover.

**Flow.**

1. A copy's previous database is dropped.
2. A read reaches that copy. In default mode `USE` does not check the database, and the statement runs on an empty database.
3. An unguarded read answers `[]`. A guarded read answers `behind` and fails over.
4. The sentence `The database '…' does not exist` is the strict mode's, so M14's classification is live only under `--strict`.

**Fix.** Follows [D18](#d18-should-a-node-answer-database-does-not-exist-or-should-the-routers-read-script-check-the-database-itself), taken 2026-12-21.

1. Start each of the six SurrealDB compose services with `--strict`, and state the same flag in the deployment's unit.
2. Check that the `-init` services and a copy's build create the database before any statement names it, and that `sweep_built` does not name a database the switch has not published.
3. **Test:** with the nodes in strict mode, a read that reaches a copy whose database was just dropped fails over. The compose config of profile `graph` shows `--strict` on each of the six services.

**Trade-offs.** A `USE` of a missing namespace or database is an error everywhere.

**Decision:** [D18](#d18-should-a-node-answer-database-does-not-exist-or-should-the-routers-read-script-check-the-database-itself).

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF9.

---

## L23. `park_set` and `switch_copy_databases` lock a set's copy rows in no shared order

**Severity:** Low. **Role:** Architect. **Kind:** Race. **When:** Latent (the sweep or a switch against a removal). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `store::park_set`, `store::switch_copy_databases`, `store::remove_copy_row`, `store::set_copy_positions` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Affects.** A lock cycle is possible in theory. Postgres aborts one transaction after `deadlock_timeout`, and the callers only log. Not measured.

**Flow.**

1. `park_set` updates a set's copy rows in physical order. `switch_copy_databases` locks them in `built` order.
2. The removal and the ordered sweep lock in `node_id` order.
3. The two orders can meet.

**Fix.**

1. Take the same pre-lock, in `node_id` order, before `park_set` and `switch_copy_databases`.
2. **Test:** M21F's shape, with the plans printed, shows both statements lock in `node_id` order.

**Trade-offs.** One ordered lock more on two rare paths.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF10.

---

## L24. A `joining` shard copy can serve the set's own database name

**Severity:** Low. **Role:** Architect. **Kind:** Correctness. **When:** Latent (a machine re-joined without a wipe). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `add_joining_copy` in [store.rs](../../../../crates/surrealastic/src/store.rs); `LaneCopy::catch_up` and `snapshot` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); the fill of a `joining` copy in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `rejoin_without_wipe` in the third-node suite. [scale.md — replacement and join](../scale.md#replacement-and-join).

**Affects.** A `joining` copy is inserted with `database` unset, so it serves the set's own name until a snapshot switches it. D13 snapshots a `joining` copy at 0 when the source is past 0. A set with an empty log serving its own name is the rejoin test's own allowance. The gap is a joining fill that skips that snapshot while the source is past 0, including a shard fill that falls through the no-source path onto the live name. On a machine re-joined without a wipe, that live name can still hold the old id's rows.

**Flow.**

1. Placement inserts a `joining` row with no database name.
2. Catch-up snapshots a `joining` copy at 0 when the source is past 0, into a second database, then switches.
3. A fill that skips that snapshot writes into the set's own name.

**Fix.**

1. A `joining` copy whose source is past 0 is filled by snapshot into a second database and switched, the same way D13 already requires. A set with an empty log may still serve its own name.
2. A shard fill that finds no catch-up source does not mark the copy `in_sync` on the live name.
3. **Test:** a machine re-joined without a wipe, with the source past 0, serves a database named for the new id, never the set's own name and never the old id's.

**Trade-offs.** Every joining fill whose source is past 0 takes a build.

**Decision:** none. The fix restores D13 and the snapshot switch.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF11. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## L25. `serve`'s exit expires `writer:{ws}` by name

**Severity:** Low. **Role:** Architect. **Kind:** Authority. **When:** Latent (a lease this writer lost in the instant before the stop). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `Served::shutdown` in [project.rs](../../../../crates/venus-graph/src/project.rs); `store::release_lease` in [store.rs](../../../../crates/surrealastic/src/store.rs).

**Affects.** The exit expires `writer:{ws}` by name, not through the fence-checked release. A lease lost in the instant before the stop could be expired while another holder has it. The fence protocol closes that window at the next holder's renew.

**Flow.**

1. `serve` stops and calls `Cluster::expire_lease` under an `is_stopped()` guard.
2. The release does not check this writer's fence.

**Fix.**

1. Add a `Layout` method that releases the lease with its own fence, and call it from `Served::shutdown`.
2. **Test:** a shutdown after the lease has moved leaves the new holder's lease in place.

**Trade-offs.** `Layout` exposes its fence to that one method.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF12.

---

## L26. A body parameter named like a guard variable

**Severity:** Low. **Role:** Security. **Kind:** hardening. **When:** Latent (a body parameter named like a guard variable). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `guard::script` in [guard.rs](../../../../crates/surrealastic/src/guard.rs); `body::accept_sql` in [body.rs](../../../../crates/surrealastic/src/body.rs).

**Affects.** A body parameter bound after the guard's could overwrite a guard variable. M13 refuses such a name at the send. The builder already names parameters `p<n>`. `accept_sql` does not check parameter names.

**Flow.**

1. A body names a parameter like one of the guard's bound variables.
2. The send refuses the name. A rule in `accept_sql` would refuse it earlier.

**Fix.**

1. `accept_sql` requires a parameter name of the form `p<n>`, the names the builder already emits.
2. Keep the send-time refusal of a guard name.
3. **Test:** `accept_sql` refuses a body whose parameter is `lsn` or any name that is not `p<n>`; a builder body still passes.

**Trade-offs.** Bodies must use that naming.

**Decision:** none. The fix strengthens the body rule. The send already refuses the overwrite.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF13. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## L27. The dev shape's seeding rule and `copies = 2`

**Severity:** Low. **Role:** Architect. **Kind:** Deployment. **When:** Latent (a deployment that joins only search nodes before the first `serve` start). **Status:** 🟢 Done (2026-12-21, docs; D19 kept the code rule). [Back to summary](#issues)

**Where:** `allocation::dev_shape` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs). [scale.md — replacement and join](../scale.md#replacement-and-join).

**Affects.** A deployment that joins only search nodes first still gets node 0 seeded into the empty graph pool.

**Flow.**

1. The first `serve` start finds pool `graph` with no real node.
2. The literal rule seeds the dev shape, including node 0.

**Fix.** Follows [D19](#d19-the-dev-shapes-seeding-rule-and-a-warning-for-copies--2), taken 2026-12-21. Keep the literal rule. The procedure is written: join the first graph node before the first `serve` start. The even-`copies` warning stays as L4's Fix left it.

**Trade-offs.** A deployment that joins only search nodes first still gets node 0 seeded.

**Decision:** [D19](#d19-the-dev-shapes-seeding-rule-and-a-warning-for-copies--2).

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF14.

---

## L28. The re-queued docs' projection is the next board's

**Severity:** Low. **Role:** Architect. **Kind:** Correctness. **When:** Latent (the extraction board). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `GraphOwner::requeue`, `jobs::claim_sha_job`, `serve`'s loop, in [project.rs](../../../../crates/venus-graph/src/project.rs) and [jobs.rs](../../../../crates/venus-graph/src/jobs.rs).

**Affects.** `lost` merges the lost items into `graph_jobs.dirty_doc_ids`. Production projection of those docs is the next board's. `wiki_sha` of a fresh re-queued row stays empty. The audit scope already says `serve` consuming rows without reading markdown is by design.

**Flow.**

1. `lost` re-queues the lost items.
2. `serve` does not yet extract `dirty_doc_ids`.
3. A fresh re-queued row keeps `wiki_sha` empty.

**Fix.** Documentation only. The projection itself stays the next board's.

1. Say in the job-row notes what a re-queue leaves (`wiki_sha`, `attempts`, `last_error`) until the extraction board projects the docs.
2. **Test:** none; a check of each statement against `requeue` and `claim_sha_job`.

**Trade-offs.** The row stays pending for a holder that does not yet project.

**Decision:** none. The scope already defers the projection.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF15. Rereview: [scale-audit-rereview1](./scale-audit-rereview1.md).

---

## L29. `project_live` is red on the base

**Severity:** Low. **Kind:** Test. **When:** Live (two timing-dependent phases). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `crates/venus-graph/tests/project.rs` (`project_live`, the "Graph not acked" phase and the "graph copy did not come back" phase).

**Affects.** The suite is red on the base. An interleaved check showed the failure is not commit-dependent. The suite is not a merge gate.

**Flow.**

1. One phase fails with "Graph not acked".
2. The other fails with "graph copy did not come back".

**Fix.**

1. Attribute both phases: which write puts the extra lsn on shard 0 in the pause window, and which copy state is stuck after the restart.
2. **Test:** `project_live` passes on the base across repeated runs, or the phase that is environmental is bounded and named.

**Trade-offs.** The attribution may show a product race rather than a test race.

**Decision:** none until the phases are attributed.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF16.

---

## L30. `monitor_live` fails on the base under load

**Severity:** Low. **Kind:** Test. **When:** Live (a loaded machine). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `crates/venus-graph/tests/monitor.rs` (`suspect`, `still down`).

**Affects.** On a loaded machine a healthy node's probe exceeds `PROBE_DIAL`, and the suspect write comes sooner than the test's pause allows.

**Flow.**

1. `SUSPECT_AFTER` is 3 misses, each probe bounded at `PROBE_DIAL`.
2. Under load a healthy probe exceeds the bound.
3. The test sees `suspect` before its pause allows, or `still down` too soon.

**Fix.**

1. Bound the test's waits on the probe's own outcome, and keep a healthy node from counting a slow probe as a miss when the node answers inside the monitor's window.
2. **Test:** `monitor_live` passes under the load of a whole live sweep.

**Trade-offs.** A longer bound delays a real suspect mark.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF17.

---

## L31. `layout_live` failed once with `key collision` on a fresh scratch

**Severity:** Low. **Kind:** Test. **When:** Latent (seen once, on 2026-12-20). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `crates/surrealastic/tests/layout_live.rs` (`a_gone_reference_abandons_the_tip`, `a_catch_up_stops_when_its_node_goes_down`); `layout::push_item` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Affects.** Two tests failed at the first write of a fresh scratch with `key collision`. Later runs of the same suite passed. The mechanism is unexplained.

**Flow.**

1. A fresh scratch database is created.
2. The first write reports `key collision`: `_layout_item:0` held another item.

**Fix.**

1. If it recurs, follow L12's apply path (`drain_queue`, items by value) and the scratch database name.
2. **Test:** the two tests, and the whole `layout_live` suite, stay green across repeated fresh scratches.

**Trade-offs.** None until it recurs.

**Decision:** none until it recurs.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF18.

---

## L32. L20's new H17 step is flaky

**Severity:** Low. **Kind:** Test. **When:** Live (one failure in five whole runs). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `third_node_live::drain_below_copies_zones` in `crates/venus-graph/tests/third_node.rs`.

**Affects.** After the drain the step saw one copy instead of two. The re-run passed.

**Flow.**

1. The drain step waits, then asserts two copies are held.
2. One run saw one copy.

**Fix.**

1. Harden the wait after the drain so the assertion sees both copies. This is the follow-up unit L20F.
2. **Test:** the H17 step passes five whole runs in a row.

**Trade-offs.** A longer wait.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF19.

---

## L33. venus-graph's suites lack `required-features`

**Severity:** Low. **Kind:** Test / hardening. **When:** Live (a feature-less `--all-targets` check). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `crates/venus-graph/Cargo.toml` (the `[[test]]` entries); `Router::testing_reset` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Affects.** The suites `query` and `enqueue` fail to compile without the `fault` feature. `Router::testing_reset` is public in release builds.

**Flow.**

1. L9 gated the test-only `Router` hooks under `fault`.
2. The suites that call them have no `required-features`.
3. `testing_reset` stays public when `fault` is off.

**Fix.**

1. Set `required-features = ["fault"]` on those suites, so a feature-less check skips them.
2. Keep `testing_reset` behind `fault`.
3. **Test:** `cargo test -p venus-graph --all-targets` without `fault` skips those suites, and a release build does not export `testing_reset`.

**Trade-offs.** A feature-less run no longer compiles those suites.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF20.

---

## L34. The e2e harness leaks one anonymous Docker volume per run

**Severity:** Low. **Kind:** Harness. **When:** Live. **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `crates/surrealastic/tests/recover.rs`, `layout_live.rs`, `live.rs`, and the venus-graph suites' throwaway Postgres helpers.

**Affects.** Each throwaway Postgres leaves an anonymous data volume. The harness removes the container without `-v`.

**Flow.**

1. The suite starts `postgres:16`.
2. Teardown runs `docker rm -f` and leaves the volume.

**Fix.**

1. Remove the throwaway Postgres with `docker rm -f -v`, as the run's `restore.sh` already does.
2. **Test:** a suite run leaves no new anonymous volume from its throwaway Postgres.

**Trade-offs.** None.

**Decision:** none. The fix has one shape.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF21.

---

## L35. Document debts the fixes left

**Severity:** Low. **Kind:** Document. **When:** Live (`recon` is red on the documents). **Status:** 🔴 Open. [Back to summary](#issues)

**Where:** `crates/venus-graph/tests/recon.rs` (`copies`, `coverage`); [scale.md](../scale.md) (the D14 wording `names_leader` reads as a promotion); [plan.md step 10](./plan.md#10-step-recover) (the scenario table has the divergence link and no `| Divergent` row); M5's guard-reply paragraph.

**Affects.** `recon` fails on the base. The documents and the assertion suite disagree.

**Flow.**

1. `names_leader` treats the word `promot` in scale.md's D14 sentences as a leader promotion.
2. Plan step 10's table does not contain the row `| Divergent`.
3. M5's paragraph does not say that on 2.7.0 a transaction reports two results for the whole guarded script, so a body error's index never reaches `FIRST_BODY_STATEMENT` and the classification falls through to a body error.

**Fix.**

1. Write the `| Divergent` scenario row plan step 10 owes, or point the assertion at the row the table already has.
2. Loosen `names_leader` if the D14 wording stays, or restate those sentences without `promot`.
3. Add the M5 line: on 2.7.0 the guarded script reports two results, and a body error falls through to `SendError::from`.
4. **Test:** `cargo test -p venus-graph --test recon` passes.

**Trade-offs.** The assertion and the documents have to agree on one wording.

**Decision:** none. This is the last wave.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF22.

---

## L36. `docker exec` at 15 s a call on this machine

**Severity:** Low. **Kind:** Environment. **When:** Live on this machine (2026-12-21). **Status:** 🟢 Accepted (2026-12-21). [Back to summary](#issues)

**Where:** The machine's Docker daemon, not the repository.

**Affects.** The `live` suite's TLS readiness loop took about ten minutes because each `docker exec` took 15 s. Other projects' containers had been restart-looping, and the daemon held hundreds of volumes.

**Flow.**

1. `docker exec` is slow on this daemon.
2. The readiness loop multiplies that delay.

**Fix.** None in the repository. The suite's own bound is the limit. A run on this machine does not read that loop as a hang before the bound.

**Trade-offs.** None.

**Decision:** none.

**Source:** [scale-audit-refindings1](./scale-audit-refindings1.md) RF23.

---

## Cross-role failure chains

Each chain was verified in source; the linked issues carry the fix.

1. **Text classification → self-fencing → no recovery.** An engine error echoing the word `fenced` ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text)) stops the writer for every set; the renew loop exits and the lease lapses within 10 s; the process never re-opens its layouts ([H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)), so a single-process deployment loses writes until a restart while looking healthy.
2. **Unbounded log → whole-log read → cap → misclassified error.** The graph log is untrimmed by design; `report_lost` and `fences_through` read it whole ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point)); past 64 MiB the SDK resets the socket and reports `Db(Io(…))`, which [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) turns into a refusal — so a divergent copy on a long-lived wiki is "refused" by its own rebuild and a behind copy is caught up without a divergence check.
3. **Shared gate → head-of-line blocking → wrong verdicts.** One mutex per node ([H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads)) puts every request behind slice reads, refills and big entries; the 400 ms claim read then counts a busy copy as `Miss`, the 2 s router read ejects a healthy node, and the 400 ms maintenance bound ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)) cancels the very delete that would shrink the log.
4. **Crash mid-claim → stranded queue.** A panic in `project` ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)) or a kill between `claim_job` and its release leaves `owner` set; neither the next holder nor the sidecar's flush can reclaim it ([M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies)).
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
| E7 | M11 | `claim_job` as A, move the lease to B, claim as B, repeat after a coalescing upsert | Confirmed | `Some`, then `None`, then `None`; row `pending`, owner `holder-a` |
| E8 | M1 | `ack = 0` set with `RejectBodyAlways`; `shard_for(1, 0)` | Confirmed | `write` → `Ok(1)`, `_repl:state (0,0,1)`, no log row, copy `refused`; `shard_for` panics |
| E9 | H1 | `Router::read_set` with `THROW "connection closed"`, then a plain read | Confirmed | `Err("timeout")`, then `Err("behind")` — the node was ejected |
| E10 | M16 | `import_failed` on two truncated JSON bodies | Confirmed | `false` (accepted) for both; a real `ERR` → `true` |
| E11 | L8 | `Cluster::conn` to a black-holed address under a 3 s timeout | Confirmed | Did not return within 3 s |
| E12 | H10 | Eight concurrent `SLEEP 500ms` on one node through `raw` | Confirmed | 4.04 s (serialised; ~0.5 s if multiplexed) |
| E13 | M6 | `run_job` with duplicate block ids ×3; a block id `h-2` in a spawned task | Confirmed | `Err("heading block id h2 repeats")`, `attempts` 1→3, row `pending`; `h-2` panicked at `project.rs` `quoted_bare`, row left `pending` with `owner` set |
| E14 | C3 | Old writer `force_lagging` after the lease moved to a new holder | Confirmed | `repl_copy.state` became `lagging` |
| E15 | M2 | `raw` with a namespace containing `⟩; USE DB …; REMOVE TABLE victim; USE NS ⟨` | Confirmed | Returned `1`; `victim` table removed on the node |
| E16 | H7 | `node_ready` on six URL forms of the live node | Confirmed | `true` for `IP:port` and `http://IP:port`; `false` in microseconds for `ws://`, `wss://`, `localhost`, `http://localhost` |
| E17 | C2 | Three graph copies, two wiped, the third paused at the claim | Blocked | Needs the `GRAPH_COPIES=3` harness; sketch kept under C2 |
| E18 | M16 | Truncated import under a real TLS listener | Blocked | Needs TLS infra; the classifier is covered by E10 |

## Coverage map

From the third pass's scenario-to-test mapping ("name" means the test was located by name, its body not read) and the second pass's plan-evidence table. scale.md has no test scenarios of its own; its rules are tested through the plan's steps. Suites were not re-run in any pass.

| Documented scenario / rule | Test function | Proves | Gaps / timing risks |
| --- | --- | --- | --- |
| Step 4 placement, weight, zones, draining, body rule | `pure.rs`: `placement`, `weight`, `zones`, `draining`, `body_rule` | homes, zone rule, the five refusals | `SET n = n + 1` not refused ([M3](#m3-the-body-rule-is-a-denylist-of-four-patterns)) |
| Step 4 lease, fenced, gap, already, divergent, atomic, range read, ack policy, one in flight, lag, TLS | `live.rs`: `lease`, `fenced`, `gap_already_divergent_atomic`, `range_read`, `ack_policy`, `one_copy_down`, `one_in_flight`, `lag_max`, `tls` (names) | step 4 scenarios | TLS covers `dial_wss` only; `node_ready` with `wss://` or a hostname untested ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)) |
| Step 5 modulo, dual, entry limit, paged reads, commit returns, queue order, key collision, cursor, fresh read, refill | `layout.rs`: `modulo`, `dual_grouping`, `entry_limit`; `layout_live.rs`: `commit_returns_and_queued_apply`, `queue_order_under_revive`, `item_table_collision_and_delete`, `cursor_and_fresh_read`, `empty_shard_refills_from_the_commit_set`, `refill_applies_commits_after_l0` (names) | queue semantics, refill, cursor | multi-chunk commit failure untested ([H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); jobs past 300 small docs untested ([H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item)) |
| Step 6–7 project, job release, serve | `project.rs`: `project_live` (body), `graph_not_acked_job` (body), `serve_holds` (name); `enqueue.rs`: `row_after_flush`, `cluster_down`, `one_claim` (bodies) | outcomes on real copies; release on a clean failure | crash between claim and release untested ([M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies)); standby takeover never asserted ([H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything)) |
| Step 8–9 router | `query.rs`: `merged_words`, `one_doc`, `exact_lookup`, `spread`, `failover`, `hedge`, `fresh_read`, `partial`, `pack_lag`, `graph_down`, `dropped_hit`, `postgres_down`, `map_reload` (names) | router outcomes incl. Postgres down | `one_doc` asserts elapsed < 3.5 s |
| recover 1–5 catch-up, snapshot stages, occupied lsn, hole, takeover | `recover.rs`: `catch_up`, `batch`, `wiped_trimmed`, `l0_before_export`, `source_too_low`, `occupied_lsn_holds_the_set`, `refused_copy`, `hole`, `fence_first`, `takeover`, `a_divergent_tip_is_quarantined` (names) | stage machine, fence-first, ack gate | whole-log reads only on tiny logs ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point)); slices over 64 MiB untested ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)) |
| recover 7–8 divergence, shard repair | `recover.rs`: `behind_is_catch_up`, `common_point`, `extra_row_gone`, `lost_before_remove`, `hole_skipped`, `version_mismatch`, `schema_drift`, `rejected_after_rebuild`, `shard_divergent`, `queued_takeover`, `acked_copy_gone` (names) | detect, rebuild, ladder, refill not sibling | a refusal on replay untested ([M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder)); wiped majority with a silent survivor untested ([C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)) |
| recover 9 retention | `recover.rs`: `retention`, `retention_cap`, `refill_after_trim`, `the_log_size_alert`, `rows_that_differ_are_found_and_rebuilt` (names) | trim rules on ≤ 100 entries | ranges past a few thousand entries untested ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)); `_layout_commit` on graph sets untested ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)) |
| Step 11 monitor, step 12 third node, step 13 graph copies | `monitor.rs`: `monitor_states`, `sweep`, `one_monitor`, `down_skips`, `red` (bodies); `third_node.rs`: all nine scenarios (bodies); `graph_copies.rs`: `majority_ack`, `no_lost_ack`, `divergent`, `short_of_ack`, `quorum_wait`, `fresh_read` (bodies) | states, health, rendezvous, replacement, ack 2 of 3, `lost` re-run | a stale writer writing copy state untested ([C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)) |

| Step 6 `Entry limit` (300 small docs → 2 entries) | Chunking by item count | A later chunk's failure is not exercised ([H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); the cut at statement boundaries inside one document is not asserted; nothing past 300 small docs is timed ([H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item)) |
| Step 10 `Atomic`, `Already`, `Fenced` | The guard's replies on a direct send | No test sends a *different* body at an lsn a copy already holds ([C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there)) |
| Step 10 catch-up tests | Replay from a source copy's log | No test plants a corrupt or reserved-table body in the source log ([H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist), [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table)) |
| Step 10 `rows_that_differ_are_found_and_rebuilt` | `verify_rows` finds an edited row | No test gives the reference a hostile table list ([H4](#h4-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies)); no test on a large set under the 400 ms bound ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands), [L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets)) |
| Step 11 `Sweep` | A moved position is stored | Not that position writes stay off the notify path ([H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops)) |
| Step 12 `Restart in delay`, `Draining` | Copies move after the delay | No test for a copy that reports a huge fence ([H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever)), `ack = 0` ([M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics)), a drain below `copies` zones ([H17](#h17-draining-below-copies-zones-silently-shrinks-redundancy)), or a shard entry every copy refuses ([M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)) |
| Step 12 all nine scenarios; step 13 six scenarios | Third node, replacement, draining, removal; `ack` 2 of 3, `lost` re-run, fresh read | A stopped writer's placement untested ([C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)); a takeover while joining copies are empty untested ([C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)); a joining copy snapshotting above the threshold untested ([H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)); see [L20](#l20-test-coverage-gaps-in-compose-third_node-and-graph_copies) |

**Rules with no test located:** reply and error classification by text ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text), [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes)); degenerate `ack` / `shard_count` rows ([M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics)); the HTTP import classifier ([M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)); `quote_ident` with `⟩` ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)); a `joining` copy never a source; catch-up refusal on replay ([M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder)).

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

The doc lines of the taken decisions landed in [scale.md](../scale.md), [recover.md](./recover.md), [divergence.md](./divergence.md), and the READMEs on 2026-12-06, each marked "audit Dn" where it sits in the design; the code changes they describe are still open in the issues above.

**Landed (2026-12-06):**

- [scale.md — when a write does not reach ack](../scale.md#when-a-write-does-not-reach-ack): a transport miss on a sent lane is an unknown outcome; the lsn stays occupied and the same body is resent until ack; the head moves back only on a body rejection from every copy (D1, [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there)).
- [scale.md — the log and guarded write](../scale.md#guarded-write): `_repl_log` stores a body digest that `already` compares; a body read back from a peer is checked before replay (D2, [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist), [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table)).
- [scale.md — write path](../scale.md#write-path): each commit entry fans out as it acks, cut at item boundaries (D3, [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); a shard entry every copy refuses is parked, the set is yellow (D6, [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever)).
- [scale.md — protocol](../scale.md#protocol): live entries alone on the gated connection, maintenance reads on a per-node pool, timeouts from the send (D4, [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads), [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)).
- [scale.md — Postgres tables](../scale.md#postgres-tables): the fence raise is bounded (D5, [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever)).
- [scale.md — writer takeover](../scale.md#writer-takeover) and [restore table](../scale.md#restore-case-by-case): the read set counts non-`joining` copies that hold a state row (D15); a set short of its majority gates its writes while router, monitor, and other workspaces run (D11); a survivor is `failed`, never rebuilt (D8); a fenced layout stops and `serve` re-claims (D10). [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference), [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease), [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything).
- [scale.md — log retention](../scale.md#log-retention) and [recover.md step 9](./recover.md#9-retention): `_layout_commit` on a graph commit set is trimmed by its own floor; `_repl_log` waits for step 14 (D9, [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)).
- [scale.md — replacement and join](../scale.md#replacement-and-join) and the [README](./README.md#running-venus-graph-serve): a drain keeps `copies` `in_sync` copies or refuses (D12, [H17](#h17-draining-below-copies-zones-silently-shrinks-redundancy)); `ack` follows the copies (D14, [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)); an empty copy snapshots above `REPL_CATCHUP_BATCH`, and a `joining` copy snapshots whenever the source is past 0 (D13, [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)); a stopped layout writes nothing (D10, [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)).
- [scale.md — divergence](../scale.md#divergence) and [divergence.md step 4](./divergence.md#4-commit-lost): `lost` receives the item ids of the discarded tail (D16, [M22](#m22-lost-cannot-re-run-the-lost-docs-in-production)).
- Restatements amended by the spec-sync run of 2026-12-06 (`.review-work/scale-audit/06-spec-sync.md`): [recover.md step 3](./recover.md#3-occupied-lsn) (D1) and [step 5](./recover.md#5-takeover) (D5, D15, D11, D8); divergence.md's steps table and [step 7](./divergence.md#2-detect) (D16, D8); plan.md [step 4](./plan.md#4-step-repl-core) (D2, D4), [step 5](./plan.md#5-step-layout) (D3, D6), and the [step 10](./plan.md#10-step-recover) Do-not (D9); scale.md's `draining` and `GRAPH_COPIES` rows (D12, D14); the README's rebuild table (D1, D6, D8).

**Landed (2026-12-21):**

- [scale.md — replica sets and policy](../scale.md#replica-sets-and-policy), [writer takeover](../scale.md#writer-takeover), and the Do-not lines: a copy counts toward `ack` only when it is `in_sync` above lsn 0 and holds a `_repl:state` row; a timed-out state read is not an answered-empty read; a catch-up at head 0 leaves the copy `joining` (D17, [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies)). The code change is still open.
- [recover.md step 5](./recover.md#5-takeover) and [plan.md step 13](./plan.md#13-step-graph-copies): the same D17 amendment.
- [scale.md — read path](../scale.md#read-path), [plan.md step 2](./plan.md#2-step-compose), and the [README](./README.md#what-runs-on-a-search-node): SurrealDB nodes start with `--strict` (D18, [M33](#m33-the-compose-nodes-run-without-strict-mode-and-a-read-of-a-dropped-database-answers-empty)). The compose flag is still open.
- [scale.md — replacement and join](../scale.md#replacement-and-join), [plan.md — shape](./plan.md#shape), and the [README](./README.md#running-venus-graph-serve): the dev shape keeps the literal seeding rule, and the first graph node is joined before the first `serve` start (D19, [L27](#l27-the-dev-shapes-seeding-rule-and-copies--2)).

**Still to land (taken 2026-12-23, rereview):**

- [scale.md — health](../scale.md#failure-detection) and the README health line: a shard waiting in `rebuild_waiting` is yellow, with the reason (D20, [M27](#m27-a-shard-waiting-in-rebuild_waiting-is-not-a-health-signal)). The code change is still open.
- [scale.md — protocol](../scale.md#protocol): `query_timeout` does not reach the WebSocket engine; a send or a read on an open socket uses the 8 s bound (D21, [M32](#m32-reads-and-writes-on-an-open-socket-to-a-paused-node-are-unbounded)). The code change is still open.

**Still to land (fixes without a decision):**

- [scale.md — defaults](../scale.md#defaults): `REPL_CATCHUP_BYTES` ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)); `REPL_LOG_ALERT_BYTES` ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)); a per-item size cap under `REPL_ENTRY_BYTES` ([H2](#h2-one-oversized-document-wedges-a-wikis-writes)); `REPL_SPOOL_DIR` if a spool stays ([M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)); the reader credential pair ([M18](#m18-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only)); the SDK's 64 MiB `max_message_size`, named once set explicitly ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)); per-knob minimums ([L2](#l2-numeric-environment-values-wrap-silently-and-configuration-knobs-accept-zero)).
- [scale.md — protocol](../scale.md#protocol): the probe resolves host names and speaks TLS ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)); guard replies carry a marker ([M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text)).
- [scale.md — guarded write](../scale.md#guarded-write): errors are classified by variant, not by text ([H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes)).
- [scale.md — write path](../scale.md#write-path): "nothing is sent to a shard" holds per entry, and `Layout::write`'s "the shards apply once" is not in the design ([H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard)); the write path drains a bounded backlog ([M12](#m12-the-shard-backlog-is-unbounded-in-memory-loaded-whole-at-takeover-and-drained-inline-on-the-write-path)).
- [scale.md — catch-up](../scale.md#catch-up): slices are bounded by bytes as well as count ([H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection)).
- [scale.md — Postgres tables](../scale.md#postgres-tables): `ack BETWEEN 1 AND copies`, `shard_count > 0` constraints ([M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics)); `namespace`, `database`, and `node_id` are validated ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)).
- [scale.md — refused body](../scale.md#refused-body): repairs retry with backoff; `refused_again` copies are replaced after the delay; a copy switched to its rebuilt database is `lagging`, never left `failed` ([M8](#m8-repairs-have-no-retry-refused_again-is-never-repaired-or-replaced-and-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed)); a refusal on replay enters the ladder ([M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder)); the snapshot is checked for truncation before the switch ([M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer)).
- [scale.md — body rule](../scale.md#guarded-write) (the body rule paragraph): the allowlist and the refused session variables ([M3](#m3-the-body-rule-is-a-denylist-of-four-patterns)); `rids` are record ids of non-`_` tables ([M4](#m4-rids-are-deleted-with-no-table-allowlist)); the invariant "same result when applied twice" is enforced only for the five listed forms ([M3](#m3-the-body-rule-is-a-denylist-of-four-patterns)).
- [scale.md — log retention](../scale.md#log-retention): the age cut is a field scan until rewritten, and the trim runs under a budget that lets it land ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)). D7 is taken: the queue omits `body`, and a log trim must not pass the oldest `_layout_commit` row ([H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed)).
- [scale.md — divergence](../scale.md#divergence) and [divergence.md step 2](./divergence.md#2-detect): the code reads the whole log first ([H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point)); a late `divergent` reply is handled on every set ([M23](#m23-late-divergent-on-a-graph-set-is-dropped-by-settle_late)); a `divergent` reply never rebuilds on the write path ([H19](#h19-a-divergent-reply-before-ack-rebuilds-inline-on-the-write-path)); `common` is computed against the snapshot's own source ([M24](#m24-common_against-picks-the-first-in_sync-copy-in-map-order-and-can-skip-lost)).
- [scale.md — writer takeover](../scale.md#writer-takeover): `rederive_head` applies the same read-set and reference rules ([M25](#m25-rederive_head-bypasses-quorum-and-extra-tail-rules)); an epoch's copies start as `joining`, not `in_sync` ([L6](#l6-an-epoch-flip-opens-in_sync-copies-on-empty-databases)).
- [scale.md — replacement and join](../scale.md#replacement-and-join), [plan.md step 12](./plan.md#12-step-third-node), [plan.md step 13](./plan.md#13-step-graph-copies): unwanted `joining` rows are removed before the `ready` gate ([M20](#m20-unwanted-joining-rows-are-never-garbage-collected)); `remove_copy_row` locks the set ([M21](#m21-remove_copy_rows-never-the-last-copy-subquery-races-under-read-committed)). D13 is taken: an empty copy snapshots above one catch-up batch, and a `joining` copy snapshots whenever the source is past 0 ([H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish)).
- [scale.md — failure detection](../scale.md#failure-detection): "Postgres is written only when a copy changes state" needs row-level triggers ([H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops)); a drain on an empty node goes straight to `removed` ([L17](#l17-drained_nodes-marks-an-empty-draining-node-removed-on-the-first-tick)); `probe_node` prefers an `in_sync` copy's database ([L19](#l19-probe_node-reads-one-arbitrary-database-and-treats-does-not-exist-as-healthy)).
- [recover.md step 3](./recover.md#3-occupied-lsn) and [step 4](./recover.md#4-hole): the resource-error list is a substring list that misses the engine's own texts ([H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes)); [step 5](./recover.md#5-takeover) Done: `unseen_since` is not reset as described ([L9](#l9-small-hardening-gaps)); [retention](./recover.md#9-retention): the trim must land under its budget ([H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands)).
- [README — Running `venus-graph serve`](./README.md#running-venus-graph-serve): workspace ids and node ids are validated ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards)); the default credentials are refused off loopback ([L1](#l1-default-root-credentials-and-plaintext-transport)); `REPL_TLS_CA` "empty uses the default web PKI roots" is false ([H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal)); note how `GRAPH_COPIES=3` is enabled, since compose does not run `venus-graph serve` ([L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated)).
- [plan.md step 6](./plan.md#6-step-project): `block_id` validation and an attempt cap in the "failure that would repeat" rule ([M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever)); [step 7](./plan.md#7-step-enqueue): a crashed claimant's row is not reclaimable ([M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies)); [step 13 Non-goals](./plan.md#non-goals): `GraphOwner::rebuild` is a no-op until step 14 ([C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference)); steps 14–15 are where the missing rules of [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design) land.
- [plan.md — shape](./plan.md#shape): the dev shape is seeded into every deployment until fixed ([L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated)).


## Escalation

The security lens found more than a couple of real vulnerability classes rather than robustness gaps — reply and error classification by text at the SurrealDB boundary ([H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes), [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text)), unguarded copy-state writes from a stale writer ([C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease)), and injection sinks at the map and API boundaries ([M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards), [M18](#m18-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only)). The trust boundary that changed most with steps 10–13 is the one between SurrealDB replies and the writer's state machine; this target should be escalated to `security-audit-review`, with taint tracking from `SendError` and `parse_reply` through `classify` to `repl_copy.state`, once H1 and M5 are fixed so the audit reviews the variant-based classifier rather than the substring one.

## Merged issue index

Where each item of this file comes from, by the old ids of the five records: [scale-audit-pass1](./scale-audit-pass1.md) ("pass 1", the first audit), [scale-audit-skilled](./scale-audit-skilled.md) ("skilled"), [scale-audit-v2](./scale-audit-v2.md) ("v2"), [third-node-issues](./third-node-issues.md) ("third-node", the plan step 12 review), and [graph-copies-review](./graph-copies-review.md) ("graph-copies", the plan step 13 review). An old id in those files maps to the item on its row here. Items of the 2026-12-05 version of this file keep their ids, except that its M11 is now [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease), its M15 is now [H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops), and the Mediums after them moved down by one.

| Item | Title | Merged from |
| --- | --- | --- |
| [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there) | A rolled-back lsn is reissued while a copy may hold the first body; the guard's `already` drops the second body there | skilled C1 |
| [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference) | Empty or `joining` copies count as the takeover quorum, and a silent survivor of a wiped majority is rebuilt from an empty reference | v2 C1, graph-copies C1 |
| [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease) | A fenced writer's layout keeps acting: placement and probe write copy state and membership, and drop databases, without the lease | v2 M3, third-node C1, third-node M1, third-node M2 |
| [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes) | Engine, I/O, and statement errors are classified by substring: engine errors count as body rejections and link words eject nodes | pass 1 L3, v2 H3, v2 L1 |
| [H2](#h2-one-oversized-document-wedges-a-wikis-writes) | One oversized document wedges a wiki's writes | pass 1 H2 |
| [H3](#h3-a-malformed-stored-body-is-replayed-as-empty-skipped-or-fails-every-refill-depending-on-the-table) | A malformed stored body is replayed as empty, skipped, or fails every refill, depending on the table | skilled H6, v2 M7 |
| [H4](#h4-verify_rows-splices-table-names-a-peer-returns-into-sql-sent-to-other-copies) | `verify_rows` splices table names a peer returns into SQL sent to other copies | skilled H1 |
| [H5](#h5-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist) | A body read from a peer is replayed under the writer's fence with only the denylist | skilled H2 |
| [H6](#h6-a-copy-can-push-the-lease-fence-to-i64max-and-a-copy-that-never-settles-holds-the-claim-forever) | A copy can push the lease fence to `i64::MAX`, and a copy that never settles holds the claim forever | skilled H5 |
| [H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal) | The health probe rejects hostnames and TLS URLs and needs an IP literal | pass 1 H1, v2 H1 |
| [H8](#h8-a-job-larger-than-one-entry-strands-its-committed-chunks-off-every-shard) | A job larger than one entry strands its committed chunks off every shard | skilled H3, v2 M2 |
| [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything) | `serve` never reclaims a writer lease, opens layouts before the router and monitor, and one wiki's quorum wait blocks everything | v2 H2, graph-copies H2 |
| [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads) | One gated socket per node serialises every wiki's writes and reads | skilled H4, v2 M9 |
| [H11](#h11-retention-scans-and-trims-under-a-400-ms-cap-inline-on-the-write-path-so-a-trim-of-more-than-a-few-thousand-rows-never-lands) | Retention scans and trims under a 400 ms cap inline on the write path, so a trim of more than a few thousand rows never lands | skilled M2, v2 H7 |
| [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point) | Whole-log reads on the claim and rebuild paths: `report_lost`, `log_fences(1..=tip)`, and `divergence_point` | v2 H4, graph-copies H1, graph-copies M1 |
| [H13](#h13-catch-up-reads-a-whole-batch-of-bodies-by-count-through-the-live-socket-and-a-slice-over-64-mib-resets-the-connection) | Catch-up reads a whole batch of bodies by count through the live socket, and a slice over 64 MiB resets the connection | pass 1 H3, v2 H5 |
| [H14](#h14-the-graph-set-stores-every-item-body-four-times-per-commit-and-neither-_repl_log-nor-_layout_commit-is-ever-trimmed) | The graph set stores every item body four times per commit, and neither `_repl_log` nor `_layout_commit` is ever trimmed | pass 1 H4, v2 M1 |
| [H15](#h15-commit-chunking-is-quadratic-in-items-and-statements-past-256-items-about-16-ms-per-item) | Commit chunking is quadratic in items and statements: past 256 items about 16 ms per item | pass 1 H5, v2 H6 |
| [H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops) | `NOTIFY repl_map` storms Postgres: every position write and 0-row update notifies, `place_all` runs per notice and stalls on serial drops | skilled M6, v2 L7, third-node H1, third-node L5 |
| [H17](#h17-draining-below-copies-zones-silently-shrinks-redundancy) | Draining below `copies` zones silently shrinks redundancy | third-node H2 |
| [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish) | New and replacement copies join by full log replay instead of snapshot, and `ack` rises before they finish | third-node H4, graph-copies H4 |
| [H19](#h19-a-divergent-reply-before-ack-rebuilds-inline-on-the-write-path) | A `divergent` reply before ack rebuilds inline on the write path | graph-copies H3 |
| [M1](#m1-degenerate-map-rows-ack--0-acks-a-write-with-nothing-committed-shard_count--0-panics) | Degenerate map rows: `ack = 0` acks a write with nothing committed, `shard_count = 0` panics | skilled M1, v2 M8 |
| [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards) | Operator strings reach SurrealQL as identifiers and HTTP as headers, and `LIKE` patterns as wildcards | pass 1 M5, v2 L3 |
| [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns) | The body rule is a denylist of four patterns | pass 1 M6 |
| [M4](#m4-rids-are-deleted-with-no-table-allowlist) | `rids` are deleted with no table allowlist | pass 1 M10 |
| [M5](#m5-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) | Guard replies are recognised by substring in arbitrary server text | pass 1 M11, v2 M5 |
| [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever) | Bad inputs panic instead of failing the job, and a repeating job error is retried every second forever | pass 1 M4, pass 1 M7, v2 L4 |
| [M7](#m7-a-shard-entry-every-copy-refuses-blocks-that-shards-queue-forever) | A shard entry every copy refuses blocks that shard's queue forever | skilled M3 |
| [M8](#m8-repairs-have-no-retry-refused_again-is-never-repaired-or-replaced-and-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed) | Repairs have no retry, `refused_again` is never repaired or replaced, and a rebuild stopped by `node is down` strands the copy `failed` | skilled M4, graph-copies M4 |
| [M9](#m9-a-catch-up-refusal-never-enters-the-refused-repair-ladder) | A catch-up refusal never enters the refused repair ladder | v2 M6 |
| [M10](#m10-rebuild_queue-errors-fail-layoutopen-so-a-slow-search-copy-takes-the-graphs-writer-down) | `rebuild_queue` errors fail `Layout::open`, so a slow search copy takes the graph's writer down | skilled M7 |
| [M11](#m11-a-graph_jobs-row-is-stranded-when-its-claimant-dies) | A `graph_jobs` row is stranded when its claimant dies | v2 M4 |
| [M12](#m12-the-shard-backlog-is-unbounded-in-memory-loaded-whole-at-takeover-and-drained-inline-on-the-write-path) | The shard backlog is unbounded in memory, loaded whole at takeover, and drained inline on the write path | pass 1 M8, pass 1 M9, v2 M10 |
| [M13](#m13-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send) | The guarded-write reply echoes every row, and every entry is validated, serialised, and echoed several times per send | pass 1 L6, skilled M5 |
| [M14](#m14-reads-after-a-database-switch-fail-as-statement-errors-instead-of-failing-over) | Reads after a database switch fail as statement errors instead of failing over | skilled M9 |
| [M15](#m15-every-write-costs-every-shard-a-transaction-cursor-only-for-shards-without-items) | Every write costs every shard a transaction, cursor-only for shards without items | skilled M10 |
| [M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer) | The snapshot transport trusts its temp file, a truncated transfer, and an unbounded peer | pass 1 M1, skilled M8, v2 M11 |
| [M17](#m17-reader-inputs-have-no-size-limits) | Reader inputs have no size limits | pass 1 M2 |
| [M18](#m18-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) | Every connection signs in as SurrealDB root, and reads are not proved read-only | pass 1 M3, v2 L8 |
| [M19](#m19-the-http-client-reads-responses-whole-and-has-no-response-size-cap) | The HTTP client reads responses whole and has no response size cap | pass 1 M12 |
| [M20](#m20-unwanted-joining-rows-are-never-garbage-collected) | Unwanted `joining` rows are never garbage-collected | third-node H3 |
| [M21](#m21-remove_copy_rows-never-the-last-copy-subquery-races-under-read-committed) | `remove_copy_row`'s "never the last copy" subquery races under `READ COMMITTED` | third-node M3 |
| [M22](#m22-lost-cannot-re-run-the-lost-docs-in-production) | `lost` cannot re-run the lost docs in production | graph-copies M2 |
| [M23](#m23-late-divergent-on-a-graph-set-is-dropped-by-settle_late) | Late `divergent` on a graph set is dropped by `settle_late` | graph-copies M3 |
| [M24](#m24-common_against-picks-the-first-in_sync-copy-in-map-order-and-can-skip-lost) | `common_against` picks the first `in_sync` copy in map order and can skip `lost` | graph-copies M5 |
| [M25](#m25-rederive_head-bypasses-quorum-and-extra-tail-rules) | `rederive_head` bypasses quorum and extra-tail rules | graph-copies M6 |
| [L1](#l1-default-root-credentials-and-plaintext-transport) | Default root credentials and plaintext transport | pass 1 L1 |
| [L2](#l2-numeric-environment-values-wrap-silently-and-configuration-knobs-accept-zero) | Numeric environment values wrap silently, and configuration knobs accept zero | pass 1 L2, v2 L5 |
| [L3](#l3-serve-handles-only-ctrl-c) | `serve` handles only Ctrl-C | pass 1 L4 |
| [L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated) | The dev shape is seeded into every deployment, and `GRAPH_COPIES` is unvalidated | v2 L2, graph-copies L1 |
| [L5](#l5-node-ids-sort-as-text) | Node ids sort as text | pass 1 L8 |
| [L6](#l6-an-epoch-flip-opens-in_sync-copies-on-empty-databases) | An epoch flip opens `in_sync` copies on empty databases | pass 1 L9 |
| [L7](#l7-sql-text-and-node-responses-reach-the-log) | SQL text and node responses reach the log | pass 1 L10 |
| [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner) | Dials have no timeout, single-flight, or negative cache; a black-holed node costs 8 s per queued entry and a paused copy hangs the job runner | skilled L5 |
| [L9](#l9-small-hardening-gaps) | Small hardening gaps | skilled L1, v2 L6 |
| [L10](#l10-clusterensure-recreates-the-old-database-name-after-every-switch) | `Cluster::ensure` recreates the old database name after every switch | skilled L2 |
| [L11](#l11-the-row-verify-pulls-50-full-rows-per-table-per-copy-on-the-probe-task-serially-over-all-sets) | The row verify pulls 50 full rows per table per copy on the probe task, serially over all sets | skilled L3 |
| [L12](#l12-query_json-makes-three-copies-of-every-result-set-items-are-cloned-about-eight-times-before-the-first-send) | `query_json` makes three copies of every result set; items are cloned about eight times before the first send | skilled L4 |
| [L13](#l13-small-postgres-sql-and-polling-costs) | Small Postgres, SQL, and polling costs | pass 1 L5, skilled L7, graph-copies L2 |
| [L14](#l14-a-refill-reads-every-_layout_item-row-with-its-body) | A refill reads every `_layout_item` row with its body | skilled L6 |
| [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design) | Design rules with no code, and `journal.rs` with no design | pass 1 L7, skilled L8 |
| [L16](#l16-remove_copy-drops-the-lane-while-catch-up-is-in-flight) | `remove_copy` drops the lane while catch-up is in flight | third-node L1 |
| [L17](#l17-drained_nodes-marks-an-empty-draining-node-removed-on-the-first-tick) | `drained_nodes` marks an empty `draining` node `removed` on the first tick | third-node L2 |
| [L18](#l18-nodestateparse-silently-maps-unknown-text-to-down) | `NodeState::parse` silently maps unknown text to `Down` | third-node L3 |
| [L19](#l19-probe_node-reads-one-arbitrary-database-and-treats-does-not-exist-as-healthy) | `probe_node` reads one arbitrary database and treats "does not exist" as healthy | third-node L4 |
| [L20](#l20-test-coverage-gaps-in-compose-third_node-and-graph_copies) | Test coverage gaps in `compose`, `third_node`, and `graph_copies` | third-node L6, graph-copies L3 |
| [L21](#l21-reallocate_delay-can-start-late-when-listen-repl_map-is-blocked) | `reallocate_delay` can start late when `LISTEN repl_map` is blocked | third-node L7 |
| [L22](#l22-implied_element_field-tolerates-in-and-out-for-every-table) | `implied_element_field` tolerates `in` and `out` for every table | graph-copies L4 |
| [H20](#h20-a-claim-that-misses-the-only-data-holding-copys-read-restarts-an-ack-1-set-on-its-empty-joining-copies) | A claim that misses the only data-holding copy's read restarts an `ack` 1 set on its empty `joining` copies | refindings1 RF1, decision R-D1 |
| [M26](#m26-rederive_reachable-still-takes-the-raw-maximum-of-whichever-copies-answer) | `rederive_reachable` still takes the raw maximum of whichever copies answer | refindings1 RF2 |
| [M27](#m27-a-shard-waiting-in-rebuild_waiting-is-not-a-health-signal) | A shard waiting in `rebuild_waiting` is not a health signal | refindings1 RF3 |
| [M28](#m28-admit_unseen-never-admits-an-unseen-copy-behind-the-head) | `admit_unseen` never admits an unseen copy behind the head | refindings1 RF4 |
| [M29](#m29-layoutdrop-leaves-spawned-lanes-detached) | `Layout::drop` leaves spawned lanes detached | refindings1 RF5 |
| [M30](#m30-a-flips-copy-whose-open-time-rebuild-failed-is-in_sync-on-empty-rows) | A flip's copy whose open-time rebuild failed is `in_sync` on empty rows | refindings1 RF6 |
| [M31](#m31-moverfinish-marks-a-copy-in_sync-before-its-rederive) | `Mover::finish` marks a copy `in_sync` before its rederive | refindings1 RF7 |
| [M32](#m32-reads-and-writes-on-an-open-socket-to-a-paused-node-are-unbounded) | Reads and writes on an open socket to a paused node are unbounded | refindings1 RF8 |
| [M33](#m33-the-compose-nodes-run-without-strict-mode-and-a-read-of-a-dropped-database-answers-empty) | The compose nodes run without strict mode, and a read of a dropped database answers empty | refindings1 RF9 |
| [L23](#l23-park_set-and-switch_copy_databases-lock-a-sets-copy-rows-in-no-shared-order) | `park_set` and `switch_copy_databases` lock a set's copy rows in no shared order | refindings1 RF10 |
| [L24](#l24-a-joining-shard-copy-can-serve-the-sets-own-database-name) | A `joining` shard copy can serve the set's own database name | refindings1 RF11 |
| [L25](#l25-serves-exit-expires-writerws-by-name) | `serve`'s exit expires `writer:{ws}` by name | refindings1 RF12 |
| [L26](#l26-a-body-parameter-named-like-a-guard-variable) | A body parameter named like a guard variable | refindings1 RF13 |
| [L27](#l27-the-dev-shapes-seeding-rule-and-copies--2) | The dev shape's seeding rule and `copies = 2` | refindings1 RF14 |
| [L28](#l28-the-re-queued-docs-projection-is-the-next-boards) | The re-queued docs' projection is the next board's | refindings1 RF15 |
| [L29](#l29-project_live-is-red-on-the-base) | `project_live` is red on the base | refindings1 RF16 |
| [L30](#l30-monitor_live-fails-on-the-base-under-load) | `monitor_live` fails on the base under load | refindings1 RF17 |
| [L31](#l31-layout_live-failed-once-with-key-collision-on-a-fresh-scratch) | `layout_live` failed once with `key collision` on a fresh scratch | refindings1 RF18 |
| [L32](#l32-l20s-new-h17-step-is-flaky) | L20's new H17 step is flaky | refindings1 RF19 |
| [L33](#l33-venus-graphs-suites-lack-required-features) | venus-graph's suites lack `required-features` | refindings1 RF20 |
| [L34](#l34-the-e2e-harness-leaks-one-anonymous-docker-volume-per-run) | The e2e harness leaks one anonymous Docker volume per run | refindings1 RF21 |
| [L35](#l35-document-debts-the-fixes-left) | Document debts the fixes left | refindings1 RF22 |
| [L36](#l36-docker-exec-at-15-s-a-call-on-this-machine) | `docker exec` at 15 s a call on this machine | refindings1 RF23 |
| [D1](#d1-what-happens-to-a-tip-lsn-whose-outcome-is-unknown) | What happens to a tip lsn whose outcome is unknown | skilled D1 |
| [D2](#d2-who-checks-a-body-read-back-from-a-peer) | Who checks a body read back from a peer | skilled D2 |
| [D3](#d3-is-a-job-larger-than-one-entry-one-unit) | Is a job larger than one entry one unit | skilled D3 |
| [D4](#d4-how-much-maintenance-traffic-shares-the-live-socket) | How much maintenance traffic shares the live socket | skilled D4 |
| [D5](#d5-what-bounds-a-peer-supplied-fence) | What bounds a peer-supplied fence | skilled D5 |
| [D6](#d6-when-a-shard-body-is-refused-by-every-copy) | When a shard body is refused by every copy | skilled D6 |
| [D7](#d7-store-each-item-body-once-on-the-commit-set) | Store each item body once on the commit set? | pass 1 D1 |
| [D8](#d8-keep-or-rebuild-a-silent-survivor-of-a-wiped-majority) | Keep or rebuild a silent survivor of a wiped majority | v2 D1 |
| [D9](#d9-trim-the-commit-queue-on-graph-sets-before-step-14) | Trim the commit queue on graph sets before step 14 | v2 D2 |
| [D10](#d10-what-should-layout-and-serve-do-once-writeris_stopped-is-true) | What should `Layout` and `serve` do once `writer.is_stopped()` is true? | third-node D1 |
| [D11](#d11-where-does-the-graph-quorum-wait-happen-on-restart) | Where does the graph quorum wait happen on restart? | graph-copies D2 |
| [D12](#d12-should-draining-remove-a-copy-when-no-spare-zone-exists-to-preserve-setcopies) | Should draining remove a copy when no spare zone exists to preserve `set.copies`? | third-node D2 |
| [D13](#d13-how-should-a-joining-copy-at-applied_lsn--0-be-filled) | How should a `joining` copy at `applied_lsn = 0` be filled? | third-node D3 |
| [D14](#d14-when-does-ack-move-from-1-to-2-as-copies-join) | When does `ack` move from 1 to 2 as copies join? | graph-copies D3 |
| [D15](#d15-which-copies-count-toward-a-takeover-quorum-when-ack--1) | Which copies count toward a takeover quorum when `ack > 1`? | graph-copies D1 |
| [D16](#d16-how-does-lost-tell-serve-which-docs-to-re-project) | How does `lost` tell `serve` which docs to re-project? | graph-copies D4 |
| [D17](#d17-what-a-claim-does-when-the-only-data-holding-copys-state-read-is-missed-while-empty-joining-copies-answer) | What a claim does when the only data-holding copy's state read is missed while empty `joining` copies answer | refindings1 R-D1 |
| [D18](#d18-should-a-node-answer-database-does-not-exist-or-should-the-routers-read-script-check-the-database-itself) | Should a node answer "database does not exist", or should the router's read script check the database itself? | refindings1 R-D2 |
| [D19](#d19-the-dev-shapes-seeding-rule-and-a-warning-for-copies--2) | The dev shape's seeding rule, and a warning for `copies = 2` | refindings1 R-D3 |

**Partial merges (bullets or steps of one issue went to different items).**

- pass 1 M12: the credential bullet is in [M2](#m2-operator-strings-reach-surrealql-as-identifiers-and-http-as-headers-and-like-patterns-as-wildcards) and the dump-size bullet in [M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer); the rest is [M19](#m19-the-http-client-reads-responses-whole-and-has-no-response-size-cap).
- skilled L1: the `https://` bullet is in [H7](#h7-the-health-probe-rejects-hostnames-and-tls-urls-and-needs-an-ip-literal), the snapshot deadline in [M16](#m16-the-snapshot-transport-trusts-its-temp-file-a-truncated-transfer-and-an-unbounded-peer), the shared holder and the Postgres error in [L9](#l9-small-hardening-gaps).
- v2 M9: the dial and request timeouts (its step 3, E11) are in [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner); the gate is [H10](#h10-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads).
- v2 L6: the `send` timeout and the mid-fan-out bullets are in [C1](#c1-a-rolled-back-lsn-is-reissued-while-a-copy-may-hold-the-first-body-the-guards-already-drops-the-second-body-there), the single-flight bullet in [L8](#l8-dials-have-no-timeout-single-flight-or-negative-cache-a-black-holed-node-costs-8-s-per-queued-entry-and-a-paused-copy-hangs-the-job-runner), the rest in [L9](#l9-small-hardening-gaps).
- v2 L7: the trigger and placement bullets are in [H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops), the `claim_job` DDL bullet in [M6](#m6-bad-inputs-panic-instead-of-failing-the-job-and-a-repeating-job-error-is-retried-every-second-forever), the monitor-tick and cadence bullets in [L13](#l13-small-postgres-sql-and-polling-costs).
- v2 L8: the router `accept_read` bullet is in [M18](#m18-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) and the public-API bullet in [L9](#l9-small-hardening-gaps) and [M18](#m18-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only); `rids` in [M4](#m4-rids-are-deleted-with-no-table-allowlist); `accept_sql` in [M3](#m3-the-body-rule-is-a-denylist-of-four-patterns); `apply` in [M13](#m13-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send); `import` in [M19](#m19-the-http-client-reads-responses-whole-and-has-no-response-size-cap); `Layout::read` in [L13](#l13-small-postgres-sql-and-polling-costs).
- pass 1 L3 is in [H1](#h1-engine-io-and-statement-errors-are-classified-by-substring-engine-errors-count-as-body-rejections-and-link-words-eject-nodes); pass 1 L6 in [M13](#m13-the-guarded-write-reply-echoes-every-row-and-every-entry-is-validated-serialised-and-echoed-several-times-per-send); pass 1 L7 in [L15](#l15-design-rules-with-no-code-and-journalrs-with-no-design).
- third-node C1, M1, and M2 are in [C3](#c3-a-fenced-writers-layout-keeps-acting-placement-and-probe-write-copy-state-and-membership-and-drop-databases-without-the-lease); its H1 and L5 are in [H16](#h16-notify-repl_map-storms-postgres-every-position-write-and-0-row-update-notifies-place_all-runs-per-notice-and-stalls-on-serial-drops); its H4 is in [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish); its L6 is in [L20](#l20-test-coverage-gaps-in-compose-third_node-and-graph_copies).
- graph-copies C1 is in [C2](#c2-empty-or-joining-copies-count-as-the-takeover-quorum-and-a-silent-survivor-of-a-wiped-majority-is-rebuilt-from-an-empty-reference); its H1 and M1 in [H12](#h12-whole-log-reads-on-the-claim-and-rebuild-paths-report_lost-log_fences1tip-and-divergence_point); its H2 in [H9](#h9-serve-never-reclaims-a-writer-lease-opens-layouts-before-the-router-and-monitor-and-one-wikis-quorum-wait-blocks-everything); its H4 in [H18](#h18-new-and-replacement-copies-join-by-full-log-replay-instead-of-snapshot-and-ack-rises-before-they-finish); its M4 in [M8](#m8-repairs-have-no-retry-refused_again-is-never-repaired-or-replaced-and-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed); its L1 in [L4](#l4-the-dev-shape-is-seeded-into-every-deployment-and-graph_copies-is-unvalidated); its L2 in [L13](#l13-small-postgres-sql-and-polling-costs); its L3 in [L20](#l20-test-coverage-gaps-in-compose-third_node-and-graph_copies).


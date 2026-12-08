# Graph copies review

> **Merged (2026-12-06).** This file's findings are merged into [scale-audit.md](./scale-audit.md), which is the record to work from. This file stays as the record of its own run; its old ids map to the merged ids through the [merged issue index](./scale-audit.md#merged-issue-index).


This review covers the code that [plan.md](./plan.md#13-step-graph-copies) step 13 added (2026-12-04): three graph copies with `ack` 2, majority takeover, short-of-ack and refused paths on a 3-copy set, the `lost` hook, and graph reads through the router. The rules are in [scale.md](../scale.md): replica sets and policy, guarded write, writer takeover, divergence, read path, and replacement and join.

Code is referenced by function name in [writer.rs](../../../../crates/surrealastic/src/writer.rs), [layout.rs](../../../../crates/surrealastic/src/layout.rs), [router.rs](../../../../crates/surrealastic/src/router.rs), [http.rs](../../../../crates/surrealastic/src/http.rs), [allocation.rs](../../../../crates/venus-graph/src/allocation.rs), [project.rs](../../../../crates/venus-graph/src/project.rs), [jobs.rs](../../../../crates/venus-graph/src/jobs.rs), and [main.rs](../../../../crates/venus-graph/src/main.rs). Issues marked **Live** happen whenever `GRAPH_COPIES=3` runs today. **Latent** issues need a larger graph, a non-dev environment, or a later step (extraction, step 14).

All six step 13 scenarios pass (`cargo test -p venus-graph --test graph_copies --features fault`). This review traced the code statically without re-running the live suite. The five fixes listed in plan.md (majority read set, catch-up divergence check, `is_commit_set`, repair source, relation `in`/`out` import) check out as described; the issues below are gaps, races, and performance problems that remain.

**Progress (2026-12-04).** Open: C1, H1–H4, M1–M6, L1–L4. Open decisions: D1–D4.

## Decisions

Decisions to make before implementing the fixes below. All decisions are **Open**; the recommended option is listed first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-what-counts-toward-a-takeover-quorum) | Which copies count toward a takeover quorum when `ack > 1`? | Non-`joining` copies with a `_repl:state` row; fall back to empty only when all `copies` answer empty (recommended) · Any non-`joining` copy (exclude `joining` only) | [C1](#c1-empty-or-joining-copies-count-as-the-takeover-quorum-and-can-discard-acked-history) | Open |
| [D2](#d2-where-the-quorum-wait-lives) | Where does the graph quorum wait happen on restart? | Start router and monitor first AND gate writes on an unfinished quorum (recommended) · Keep `Layout::open` blocking; only reorder `serve` startup | [H2](#h2-quorum-wait-blocks-layoutopen-and-delays-router-and-monitor-in-serve) | Open |
| [D3](#d3-when-ack-rises-during-a-1-to-3-scale-up) | When does `ack` move from 1 to 2 as copies join? | Keep `ack` at 1 until 2 copies are `in_sync`, then promote `ack` to 2 (recommended) · Raise `copies` and `ack` together and accept write stalls during join | [H4](#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish) | Open |
| [D4](#d4-how-lost-names-the-docs-to-re-run) | How does `lost` tell `serve` which docs to re-project? | Read item ids from `_layout_commit:{common+1}..` on the divergent copy and merge into `graph_jobs.dirty_doc_ids` (recommended) · Encode doc ids into `Entry.tag` | [M2](#m2-lost-cannot-re-run-the-lost-docs-in-production) | Open |

### D1. What counts toward a takeover quorum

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

**Impact.** If two of three graph disks are permanently lost at once, takeover now waits for the third copy (or operator restore from step 14 backup) instead of silently restarting from 0. Normal takeovers with ≥ 2 populated copies are unchanged.

---

### D2. Where the quorum wait lives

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

**Impact.** No change to safety or fencing: no graph lsn is ever issued before a majority is fenced and read. If Option 1 is chosen, `graph_copies.rs`'s `quorum_wait` test updates to assert that the first *write* waits (while reads succeed) instead of asserting that `open_writer_with` hangs.

---

### D3. When `ack` rises during a 1-to-3 scale-up

**In one sentence.** Raising a wiki from 1 graph copy to 3 should keep `ack = 1` until a second copy is actually `in_sync`, instead of raising `ack` to 2 immediately and stalling every write while the new copies populate.

**Surrounding context & data flow.** `set_graph_copies(ws, 3)` runs one `UPDATE repl_set SET copies = 3, ack = 2`. On the next placement pass, `Layout::place_set` calls `writer.refresh_policy(&set)` *before* the new copies finish filling. Because graph logs are untrimmed (and `start_catch_up` replays from lsn 1 instead of snapshotting — see [H4](#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish)), only node 0 is `in_sync` while nodes 4 and 5 spend minutes replaying history. The very next write commits on node 0, enters `settle_short` waiting for a 2nd ack, occupies its lsn, and blocks all further writes until a join finishes.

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
- **Raise `copies` and `ack` together (today).** One SQL statement, and every live graph write blocks for the full duration of the first copy's join (and risks [C1](#c1-empty-or-joining-copies-count-as-the-takeover-quorum-and-can-discard-acked-history) if restarted mid-join).

**Impact.** During the join window durability remains 1-of-1 (same as before the scale-up started); the moment a second copy reaches `in_sync`, `ack = 2` engages without operator intervention.

---

### D4. How `lost` names the docs to re-run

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

**Impact.** Affects only the commit-set divergence path (`report_lost` → `GraphOwner::lost` → `requeue`). No per-write overhead.

---

## Issues

| # | Severity | Issue | When | Decision | Status |
| --- | --- | --- | --- | --- | --- |
| [C1](#c1-empty-or-joining-copies-count-as-the-takeover-quorum-and-can-discard-acked-history) | Critical | Empty or `joining` copies count as the takeover quorum and can discard acked history | Live | [D1](#d1-what-counts-toward-a-takeover-quorum) | Open |
| [H1](#h1-report_lost-reads-the-entire-_repl_log-with-bodies) | High | `report_lost` reads the entire `_repl_log` with bodies | Live (large graph) | — | Open |
| [H2](#h2-quorum-wait-blocks-layoutopen-and-delays-router-and-monitor-in-serve) | High | Quorum wait blocks `Layout::open` and delays router and monitor in `serve` | Live | [D2](#d2-where-the-quorum-wait-lives) | Open |
| [H3](#h3-a-divergent-reply-before-ack-rebuilds-inline-on-the-write-path) | High | A `divergent` reply before ack rebuilds inline on the write path | Live | — | Open |
| [H4](#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish) | High | New graph copies join by full log replay, not snapshot, and `ack` rises before they finish | Live | [D3](#d3-when-ack-rises-during-a-1-to-3-scale-up) | Open |
| [M1](#m1-takeover-compares-whole-logs-with-unbounded-log_fences1tip) | Medium | Takeover compares whole logs with unbounded `log_fences(1..=tip)` | Live (large graph) | — | Open |
| [M2](#m2-lost-cannot-re-run-the-lost-docs-in-production) | Medium | `lost` cannot re-run the lost docs in production | Live (`serve`) | [D4](#d4-how-lost-names-the-docs-to-re-run) | Open |
| [M3](#m3-late-divergent-on-a-graph-set-is-dropped-by-settle_late) | Medium | Late `divergent` on a graph set is dropped by `settle_late` | Live | — | Open |
| [M4](#m4-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed) | Medium | A rebuild stopped by `node is down` strands the copy `failed` | Live | — | Open |
| [M5](#m5-common_against-picks-the-first-in_sync-copy-in-map-order-and-can-skip-lost) | Medium | `common_against` picks the first `in_sync` copy in map order and can skip `lost` | Live | — | Open |
| [M6](#m6-rederive_head-bypasses-quorum-and-extra-tail-rules) | Medium | `rederive_head` bypasses quorum and extra-tail rules | Live (rare) | — | Open |
| [L1](#l1-loopback-graph-nodes-are-hard-coded-and-graph_copies-is-unvalidated) | Low | Loopback graph nodes are hard-coded and `GRAPH_COPIES` is unvalidated | Latent (non-dev) | — | Open |
| [L2](#l2-quorum-wait-polls-every-20-ms) | Low | Quorum wait polls every 20 ms | Live | — | Open |
| [L3](#l3-test-coverage-gaps-in-compose-and-graph_copies) | Low | Test coverage gaps in `compose` and `graph_copies` | Live | — | Open |
| [L4](#l4-implied_element_field-tolerates-in-and-out-for-every-table) | Low | `implied_element_field` tolerates `in` and `out` for every table | Latent | — | Open |

## Fix order

1. **C1.** Data loss on a normal 1-to-3 scale-up restart or double-wipe with one slow node. Fix before enabling `GRAPH_COPIES=3` anywhere.
2. **H2** and **H4.** Both break availability during the exact events step 13 exists for (two nodes down during a restart, and scaling 1 to 3 live).
3. **H1** and **H3.** Both turn a single divergent copy on a non-trivial graph into an outage: H1 makes the copy unrepairable past the 8 s query timeout; H3 stalls acked writes behind a full export/import.
4. **M3**, **M4**, and **M5.** All three are small fixes on the divergence/rebuild path; M4 closes the open follow-up already noted in plan.md.
5. **M1** and **M2.** M1 prevents takeover timeouts and silent divergence misses as untrimmed graph logs grow; M2 makes `lost` actually re-project the lost docs under `serve`.
6. **M6.** Small alignment between `rederive_head` and `elect_reference`.
7. **L1–L4.** Configuration hygiene, poll backoff, test coverage, and tighter import error matching.

---

## C1. Empty or `joining` copies count as the takeover quorum and can discard acked history

**Severity:** Critical. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) steps 2 and 4 ("any majority overlaps any acknowledged pair"), [scale.md — replacement and join](../scale.md#replacement-and-join) ("a `joining` copy is filled by snapshot from an in-sync copy"). Code: `Writer::fence_read_set`, `read_one`, `reference_of`, `Writer::promote_at_head`, and `Writer::load_set` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A wiki starts with 1 graph copy on node 0 at lsn 500. `set_graph_copies(ws, 3)` sets `copies = 3, ack = 2`.
2. Placement (`Layout::place_set`) inserts `joining` rows for nodes 4 and 5 in `repl_copy`, before their databases are created or filled.
3. `serve` restarts (or the writer lease moves) while nodes 4 and 5 are still empty and node 0 is `down` or misses `PROBE_DIAL` (400 ms).
4. `fence_read_set` computes `majority = read_set_need(2, 3) = 2`. `read_one` sees no database on nodes 4 and 5 and returns `CopyRead::Empty(Seen { applied: 0, applied_fence: 0, row: false, pg_state: "joining" })`.
5. `fence_read_set` inserts both into `confirmed`. `confirmed.len() >= 2` is true, so the claim returns without node 0.
6. `reference_of` filters out `lagging`, `refused`, and `failed` — it does **not** filter out `joining` or `row: false`. It elects node 4 at `(0, 0)` as the reference.
7. `promote_at_head` marks nodes 4 and 5 `in_sync` in memory and Postgres. Because `ack > 1` and `read` is non-empty, `load_set` leaves `unseen` empty. Pool health becomes **green** on two empty databases.
8. The next write issues lsn 1 under the new fence and acks on nodes 4 and 5.
9. Node 0 returns, receives an entry expecting `prev = 1` (or catches up), and hits `divergent`. `Mover::note_out` computes `common = 0`, rebuilds node 0 **from an empty copy**, calls `report_lost` for the entire history, and `drop_database` deletes node 0's database containing all 500 acked commits. Shards still have cursors at 500, so new commits starting at 1 are skipped as behind the cursor.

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

The same bug occurs after a double disk wipe (nodes 4 and 5 wiped, node 0 briefly slow or down): two empty volumes outvote the surviving copy and wipe it.

**Fix.**

1. Exclude `joining` copies (in `repl_copy.state`) from `live` in `fence_read_set`, from `reference_of`, and from `promote_at_head`. A `joining` copy has never been part of an ack quorum.
2. In `fence_read_set`, a `CopyRead::Empty` (`row: false`) copy does not count toward `majority` when `ack > 1` unless **every** configured non-`joining` copy of the set answered `Empty` (the genuine brand-new set or all-copies-wiped rebuild case).
3. In `reference_of`, never elect a `joining` copy; prefer any copy with `row: true` over `row: false`.
4. Update [scale.md — writer takeover](../scale.md#writer-takeover) to state explicitly that the majority read set is formed from non-`joining` copies that hold `_repl:state` (or all configured copies when every copy is empty).

**Trade-offs.** If two of three graph volumes are permanently wiped and lost at once, the claim now waits for the surviving third copy (or operator restore) instead of silently restarting from 0. That is the safe behavior for a majority-acked durable store.

**Decision:** [D1. What counts toward a takeover quorum](#d1-what-counts-toward-a-takeover-quorum).

---

## H1. `report_lost` reads the entire `_repl_log` with bodies

**Severity:** High. **When:** Live on any graph with a non-trivial history (graph logs are untrimmed before step 14). **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [scale.md — the log](../scale.md#the-log) ("range of ids is a key-range read in `lsn` order"), [scale.md — snapshot](../scale.md#snapshot) step 2. Code: `report_lost` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and `link::dial` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Flow.**

1. A graph copy diverges at lsn `N` with `common = N - 1`. Its `_repl_log` holds all `N` commits, each containing full page/heading/mention statements and `_layout_item` payloads, because `trim_graph` is off until step 14.
2. `LaneCopy::snapshot` acquires the copy's build lock (`copy_build`) and a node build slot (`build_slot`), exports the reference, and calls `report_lost`.
3. `report_lost` executes `SELECT * FROM _repl_log;` — loading every row and every `body` from lsn 1 through `N` into SurrealDB's response and deserializing all of them in `entries_from_log`, only to keep `entry.lsn > common` and discard every field except `tag`.
4. Once the log exceeds what SurrealDB can serialize and send inside the 8 s `query_timeout` (`link.rs`), `report_lost` errors.
5. `snapshot` aborts, drops the export dump, releases the build slot, and leaves the copy `failed`. Every retry hits the same timeout: a divergent copy of a large graph can never be rebuilt and its lost jobs are never reported.

**Fix.**

1. Replace `SELECT * FROM _repl_log;` with a key-range read projecting only the fields needed:
   `SELECT id, tag FROM _repl_log:{from}..;` where `from = common + 1`.
2. Page the read in `REPL_CATCHUP_BATCH` chunks if the divergent tail itself can be large.
3. Parse `(lsn, tag)` directly without deserializing `body` through `entries_from_log`.

**Trade-offs.** None. Bounded O(tail) I/O and memory instead of O(history), matching the log's integer-key range-read invariant.

---

## H2. Quorum wait blocks `Layout::open` and delays router and monitor in `serve`

**Severity:** High. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) step 2 ("fewer than that reachable: that set's writes wait"), [scale.md — failure detection](../scale.md#failure-detection) (Red: "writes wait, reads continue from any in-sync copy"). Code: `Writer::fence_read_set` in [writer.rs](../../../../crates/surrealastic/src/writer.rs), `Layout::open` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `serve` in [project.rs](../../../../crates/venus-graph/src/project.rs).

**Flow.**

1. Two of three graph nodes (`:28734` and `:28735`) are down. `:28730` is up and holds an `in_sync` copy.
2. `venus-graph serve` starts (or restarts after a crash or deploy).
3. `serve` loops over `workspaces`, calling `open_writer_with` → `Layout::open` → `Cluster::claim` → `Writer::load_set` → `Writer::fence_read_set` for each workspace **before** calling `Monitor::start` or `Router::start`.
4. `fence_read_set` loops indefinitely waiting for `confirmed.len() >= 2` (it only breaks early when `!any_answer`, and `:28730` *is* answering).
5. `serve` hangs inside the first affected workspace's `Layout::open`:
   - `Router::start` never runs: **no reads** (neither graph reads from `:28730` nor search reads) are served by this process.
   - `Monitor::start` never runs: if this process was the monitor candidate, node states stop updating cluster-wide.
   - Subsequent workspaces in `VENUS_GRAPH_WORKSPACES` never claim their leases, even if they live on healthy graph nodes.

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

**Fix.**

1. In `project::serve`, start `Monitor` and `Router` **before** opening workspace layouts, and open each workspace layout independently (or in background tasks) so one blocked wiki cannot starve others.
2. In `Writer::load_set` / `fence_read_set`, when `ack > 1` and a majority does not answer within `config.down`, allow the claim to finish with the set marked `quorum_pending` (no head chosen yet, writes gate on completing the majority read + fence before issuing an lsn) rather than blocking `Layout::open` forever.

**Trade-offs.** See [D2](#d2-where-the-quorum-wait-lives). Starting monitor and router first has zero downside and fixes process-wide availability immediately; gating writes instead of `Layout::open` also lets shards, probes, and placement run for that wiki while the graph quorum is out.

---

## H3. A `divergent` reply before ack rebuilds inline on the write path

**Severity:** High. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [scale.md — write path](../scale.md#write-path) ("the ack waits for the `ack`-th fastest copy, not the slowest"). Code: `Writer::write`, `Mover::settle_short`, and `Mover::note_out` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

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

---

## H4. New graph copies join by full log replay, not snapshot, and `ack` rises before they finish

**Severity:** High. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [plan.md step 13](./plan.md#13-step-graph-copies) ("The new copies join by snapshot from :28730 plus catch-up"), [README — running `venus-graph serve`](./README.md#running-venus-graph-serve) ("Raising it later is in place: the new copies join by snapshot"). Code: `set_graph_copies` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs), `Layout::place_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `Writer::refresh_policy`, `LaneCopy::catch_up`, and `Writer::load_set` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A wiki has been running on 1 graph copy (`:28730`) with 100 000 commits. Graph logs are not trimmed (`trim_graph = false`), so `_repl_log:1..=100000` is intact.
2. An operator raises `GRAPH_COPIES=3` (`set_graph_copies`), which immediately updates `repl_set` to `copies = 3, ack = 2`.
3. `Layout::place_set` runs:
   - Calls `writer.refresh_policy(&set)` **first**, raising the writer's live `ack` from 1 to 2 while only 1 copy is `in_sync`.
   - Inserts `joining` copies on nodes 4 and 5 and calls `start_catch_up` (with `rebuild: false`).
4. `LaneCopy::catch_up` reads `applied = 0` on nodes 4 and 5, applies schema, then reads `_repl_log:1..=500` from node 0. Because entry 1 still exists (untrimmed), `catch_up` **never snapshots** — it replays all 100 000 commits one guarded SurrealQL transaction at a time, sequentially per copy.
5. Meanwhile, every live write hits `ack = 2` with only 1 `in_sync` copy (plus 2 `catching` copies whose lanes are busy behind 100 000 replay transactions). The first write commits on node 0, enters `settle_short`, occupies its lsn, and blocks **all writes** to the wiki until at least one copy finishes replaying all 100 000 entries.
6. If the writer restarts mid-join, `load_set` enters the fill loop and replays the joining copies sequentially inside the claim while `at_head < ack`.

**Fix.**

1. For an empty (`applied == 0`) copy whose target `to` exceeds a threshold (for example `REPL_CATCHUP_BATCH` or `0` for `joining` copies when `to > 0`), take a snapshot from the source (`LaneCopy::snapshot`) and catch up only from `L0`, instead of replaying from lsn 1.
2. Do not raise `ack` to 2 until at least 2 copies are `in_sync` (see D3), or keep `repl_set.ack = 1` until `place_set` observes `in_sync` copies >= target `ack` and promotes `ack` atomically.
3. Update [plan.md](./plan.md#13-step-graph-copies) and [README.md](./README.md#running-venus-graph-serve) if small sets still replay below the threshold.

**Trade-offs.** Exporting + importing a snapshot takes a build slot (`REPL_MAX_BUILDS_PER_NODE`) and briefly doubles disk on the target node, which is already budgeted by the design. Replaying below a small threshold (e.g. `< REPL_CATCHUP_BATCH`) avoids HTTP export overhead for tiny/fresh wikis.

**Decision:** [D3. When `ack` rises during a 1-to-3 scale-up](#d3-when-ack-rises-during-a-1-to-3-scale-up).

---

## M1. Takeover compares whole logs with unbounded `log_fences(1..=tip)`

**Severity:** Medium. **When:** Live on any graph with a large untrimmed log. **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) step 4 and [recover-spec-review M1](./recover-spec-review.md#m1-the-common-point-of-a-trimmed-log-is-0). Code: `Writer::fences_through`, `Writer::tail_of`, `Writer::prefix_of`, and `Mover::common_against` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `link::log_fences` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Flow.**

1. On every takeover of a 3-copy graph set, `elect_reference` calls `tail_of` for `(candidate, other)` against each other copy in `read` (up to 2 pairs = 4 calls to `fences_through`).
2. `fences_through` runs `SELECT id, fence FROM _repl_log:1..={tip};` in a single unbounded query.
3. With 500 000 untrimmed graph entries, each call transfers hundreds of thousands of rows over WebSocket and builds a full `BTreeMap<i64, i64>`, even though `common_point` starts from `tip` and almost always returns after checking 1 row.
4. When `log_fences` hits the 8 s `query_timeout`, `tail_of` returns `Tail::Unreadable`. `elect_reference` treats `Tail::Unreadable` identically to `Tail::Agree` — silently failing to detect a divergent copy at takeover.

**Fix.**

1. Check the single tip row `_repl_log:{tip}` on both copies first. Under the guard's `prev_fence` chain, matching `(tip, fence)` guarantees matching prefixes below `tip` (no further read needed for the common case where logs agree).
2. Only on a mismatch at `tip`, page backward from `tip` in `REPL_CATCHUP_BATCH` key-range slices (`_repl_log:{from}..={to}`) until the first matching `(lsn, fence)` is found.
3. Reuse the same backward-paged helper in `tail_of`, `common_against`, and `divergence_point` (which currently issues 2 queries **per lsn** in a loop up to 10 000 iterations = 20 000 round trips in the worst case).

**Trade-offs.** Two 1-row reads on the fast path instead of two whole-table range reads; bounded memory and latency on large histories, and removes the silent `Unreadable → Agree` failure mode.

---

## M2. `lost` cannot re-run the lost docs in production

**Severity:** Medium. **When:** Live under `venus-graph serve`. **Status:** Open. [Back to summary](#graph-copies-review)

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

**Fix.**

1. Have `surrealastic` (or a layout-level commit-set callback) collect the affected `item` ids from `_layout_commit:{common+1}..` on the divergent copy before it is dropped, alongside the log tags (see D4).
2. In `requeue`, merge those doc ids into `graph_jobs.dirty_doc_ids` (deduplicated) and preserve any existing non-empty `wiki_sha` (or resolve from `last_flushed`).
3. Ensure `serve` never deletes a re-queued row with non-empty `dirty_doc_ids` without projecting them (or marks a full-reconcile flag when `wiki_sha` is empty).

**Trade-offs.** Reading `_layout_commit:{common+1}..` stays small (bounded by the divergent tail) and keeps `surrealastic` free of Venus types (`item` is already an opaque string in `_layout_commit`).

**Decision:** [D4. How `lost` names the docs to re-run](#d4-how-lost-names-the-docs-to-re-run).

---

## M3. Late `divergent` on a graph set is dropped by `settle_late`

**Severity:** Medium. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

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

1. In `settle_late`, handle `ApplyStatus::Divergent` for **every** set (both shards and commit sets) by calling `mover.note_out(&set_id, &node, lsn).await` (which, with H3 fixed, marks the copy `failed` immediately and spawns the rebuild/refill).
2. Guard against duplicate concurrent rebuilds on the same copy (`note_out` checks `copy.state == "failed" || copy.catching` before spawning).

**Trade-offs.** None. A late `divergent` reply is proof of divergence; ignoring it only leaves stale or conflicting rows readable.

---

## M4. A rebuild stopped by `node is down` strands the copy `failed`

**Severity:** Medium. **When:** Live (this is the open follow-up recorded in [plan.md step 13](./plan.md#13-step-graph-copies)). **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [plan.md step 13](./plan.md#13-step-graph-copies) ("Open follow-up"), [scale.md — snapshot](../scale.md#snapshot) steps 5–6. Code: `LaneCopy::catch_up`, `LaneCopy::snapshot`, `Mover::finish`, and `Mover::rebuild` in [writer.rs](../../../../crates/surrealastic/src/writer.rs); `Layout::probe_set` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. Node 5 is paused long enough for the monitor to mark it `down`, then unpaused.
2. Before the monitor's next probe writes `up`, a write or catch-up detects node 5 is divergent, marks it `failed` (`reason = 'divergent'`), and spawns `Mover::rebuild`.
3. `LaneCopy::catch_up` (with `rebuild: true`) runs `snapshot` — which does **not** check `job.down`. The export, import, and `switch_copy_database` succeed, so node 5 now serves the rebuilt database at `L0`.
4. `catch_up` enters the tail loop (`while applied < to`) and hits `if node_is_down(&job.down, &self.node_id) { anyhow::bail!("node 5 is down"); }`.
5. Two outcomes depending on whether writes landed after `L0`:
   - **Tail needed (`applied < to`):** `catch_up` returns `Err("node 5 is down")`. `Mover::finish` clears `catching = false`, checks `if !refused_or_failed(&copy.state)` — which is **false** because the state is still `"failed"` — and leaves node 5 `failed` in both memory and Postgres. `Layout::probe_set` skips `failed` copies, so nothing retries until a writer restart/takeover.
   - **No tail needed (`applied >= to`):** `catch_up` returns `Ok(applied)`. `Mover::finish` sees `down == true`, sets `copy.state = "lagging"` in **memory** only, sets `revive = false`, and skips `store::set_copy_state`. Memory says `lagging` (so `probe_set` will eventually catch it up and write `in_sync` — this is why the test passed 3 of 3 times), while Postgres keeps `state = 'failed'` until that later catch-up completes.
   - **Failed before switch:** If `snapshot` itself fails (for example `node 5` briefly unreachable), `finish` also leaves the copy `failed` with nothing in the same writer to retry it.

**Fix.**

1. Inside `LaneCopy::snapshot`, right after `switch_copy_database` succeeds (or in `Mover::rebuild` when a switch occurred), transition the copy from `failed` to `lagging` in memory and Postgres (`store::set_copy_state(..., "lagging")`). After a successful switch, the divergent database is gone; the copy is now merely behind and belongs to the probe's normal catch-up retry loop.
2. In `Mover::finish`, when `down == true` and `copy.state` changes to `"lagging"` from `"failed"` or `"joining"`, write `"lagging"` to Postgres so Postgres and memory agree.
3. For a `failed (reason = 'divergent')` copy whose rebuild failed **before** the switch, either retry with backoff inside `spawn_repair` (stopping on `writer.stopped` or once the copy leaves `failed`), or let `probe_set` re-trigger `rebuild`/`refill_shard` for `failed` copies whose reason is `divergent` when not in backoff.

**Trade-offs.** Retrying a pre-switch failed rebuild with backoff removes the last case where a transient transport hiccup during repair permanently strands a copy until takeover.

---

## M5. `common_against` picks the first `in_sync` copy in map order and can skip `lost`

**Severity:** Medium. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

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

---

## M6. `rederive_head` bypasses quorum and extra-tail rules

**Severity:** Medium. **When:** Live (rare: requires transport failure on every copy while a successor lsn is already issued). **Status:** Open. [Back to summary](#graph-copies-review)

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

---

## L1. Loopback graph nodes are hard-coded and `GRAPH_COPIES` is unvalidated

**Severity:** Low. **When:** Latent (non-dev deployments, or misconfigured `GRAPH_COPIES`). **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [plan.md step 13](./plan.md#13-step-graph-copies) ("`GRAPH_COPIES` (1 by default, 3 on this profile), `ack` a majority"). Code: `GRAPH_NODES`, `seed_nodes`, `graph_copies_pool`, and `graph_ack` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs), [docker-compose.yml](../../../../docker-compose.yml).

**Flow.**

1. Whenever `GRAPH_COPIES > 1`, `seed_nodes` and `graph_copies_pool` unconditionally insert loopback rows `("4", "graph", "http://127.0.0.1:28734", "4")` and `("5", "graph", "http://127.0.0.1:28735", "5")` into `repl_node`. In any multi-host deployment where real graph nodes were joined via `Cluster::join_node`, migrating with `GRAPH_COPIES=3` injects two bogus localhost nodes into the `graph` pool that placement will try to assign copies to.
2. `set_graph_copies` does not validate `copies` against the number of distinct zones/nodes in pool `graph` (or warn on even counts like `copies = 2`, where `graph_ack(2) = 2` gives zero fault tolerance). Setting `GRAPH_COPIES=4` on 3 nodes sets `copies = 4, ack = 3` — the set can never be green and loses writes on any single node failure.
3. Plan.md states "`GRAPH_COPIES` (1 by default, 3 on this profile)", but `docker-compose.yml` only mentions `GRAPH_COPIES=3` in a comment; there is no `venus-graph` service or env setting wired to the `graph` profile.

**Fix.**

1. Seed `GRAPH_NODES` only when the `graph` pool has no non-dev nodes (or gate dev seeding behind a dev flag / only when fewer than `copies` graph nodes exist and node 0 is loopback).
2. Validate `copies >= 1` and `copies <= distinct_zones(pool = 'graph')` in `set_graph_copies` (or reject when `ack > available_zones`).
3. Align plan.md's wording with compose (or add `GRAPH_COPIES` to the env documentation).

**Trade-offs.** None.

---

## L2. Quorum wait polls every 20 ms

**Severity:** Low. **When:** Live (during any graph quorum outage). **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** `Writer::fence_read_set` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. Two of three graph nodes are down (refusing TCP immediately) while one node is up.
2. `fence_read_set` hits `tokio::time::sleep(Duration::from_millis(20)).await` on every pass.
3. Because TCP `ECONNREFUSED` returns in < 1 ms, each waiting workspace claim attempts ~50 WebSocket dials per second per down node for the entire outage (hours if a node is dead), churning sockets, logs, and CPU.

**Fix.**

1. Use exponential backoff in `fence_read_set` when `!moved` (for example starting at 20 ms and doubling up to `self.cluster.config().probe`, 1 s), resetting to 20 ms whenever a copy moves or confirms.

**Trade-offs.** Worst-case recovery latency after a second node comes back rises from 20 ms to at most 1 s (the probe interval), while cutting dial traffic by 50x during an outage.

---

## L3. Test coverage gaps in `compose` and `graph_copies`

**Severity:** Low. **When:** Live. **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** [plan.md Exit 1 and step 13](./plan.md#13-step-graph-copies). Code: [compose.rs](../../../../crates/venus-graph/tests/compose.rs), [graph_copies.rs](../../../../crates/venus-graph/tests/graph_copies.rs).

**Flow.**

1. `compose.rs` still checks only three services (`surreal-graph`, `surreal-search-0`, `surreal-search-1`). The new `surreal-graph-1` (`:28734`), `surreal-graph-2` (`:28735`), and their `-init` services are not asserted for loopback-only publish, distinct volumes, 1 GB cap, `64MB` cache, user 65532, or profile isolation.
2. `graph_copies.rs` `no_lost_ack` verifies only `_repl_log` tags (`tag_at`), not that actual graph data (`page`, `heading`, `mention`, and `TYPE RELATION` edges `contains`/`mentions`, whose import errors `http.rs` now ignores) survived the snapshot import on `:28734`.
3. No scenario tests:
   - Takeover propagating an unacked entry that **is** the tip of the majority reference before issuing a new lsn (plan line 960).
   - A writer takeover occurring while `GRAPH_COPIES=3` joining copies are still empty (would have caught C1).
   - `fresh_read` against a divergent copy or with `Router` reading from all 3 copies when all are up.
4. `graph_copies.rs` casts `&Layout` to `&'static Layout` via `unsafe` after dropping a `tokio::sync::MutexGuard` in `majority_ack` and `divergent`. It is sound today only because nothing mutates `env.layout` until the spawned task finishes or is aborted; a panic before `abort()` would be UB. Wrapping `Layout` in `Arc` eliminates the `unsafe`.

**Fix.**

1. Extend `compose.rs` to assert all six SurrealDB services under profile `graph`.
2. In `no_lost_ack`, query `page`, `heading`, and `->contains->heading` on all three graph copies after rebuild.
3. Add a test for C1 (takeover while nodes 4 and 5 are empty/joining and node 0 is slow/down) and a test for unacked reference-tip propagation on a 3-copy graph set.
4. Store `Option<Arc<Layout>>` in `Env.layout` and remove the `unsafe` casts.

**Trade-offs.** Adds a few seconds to the live suite; catches real regressions in snapshot import and takeover.

---

## L4. `implied_element_field` tolerates `in` and `out` for every table

**Severity:** Low. **When:** Latent (if any non-relation table defines a field named `in` or `out`). **Status:** Open. [Back to summary](#graph-copies-review)

**Where:** `implied_element_field` and `import_failed` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. SurrealDB v2.7's `/export` emits `DEFINE FIELD in` and `DEFINE FIELD out` on `TYPE RELATION` tables even though `DEFINE TABLE ... TYPE RELATION` already creates them, causing `/import` to return `"The field 'in' already exists"` / `"The field 'out' already exists"`.
2. `implied_element_field` ignores `"The field 'in' already exists"` and `"The field 'out' already exists"` unconditionally, regardless of which statement failed.
3. If an import ever runs into a non-empty database or a schema conflict on a regular table field named `in` or `out`, that error is silently ignored.

**Fix.**

1. Keep the tolerance, and tighten it only if needed by inspecting the export statements (or stripping duplicate implied `DEFINE FIELD in/out ON <relation_table>` lines during export/import, or matching SurrealDB's behavior per version in a test). Also ensure the import target is always a freshly created empty database (already true in `LaneCopy::snapshot`).

**Trade-offs.** On a freshly created empty database, the practical risk is low; documenting the assumption and testing relation-table row survival (L3) is sufficient unless non-relation tables add `in`/`out` fields.

---

## Doc updates

Alongside the fixes above, three documentation lines need alignment:

- [scale.md — writer takeover](../scale.md#writer-takeover) step 2: clarify that a majority for `ack > 1` counts non-`joining` copies that hold a `_repl:state` row (or all configured copies when every copy is empty), per [C1](#c1-empty-or-joining-copies-count-as-the-takeover-quorum-and-can-discard-acked-history).
- [plan.md step 13](./plan.md#13-step-graph-copies) and [README.md](./README.md#running-venus-graph-serve): keep "join by snapshot" in sync with [H4](#h4-new-graph-copies-join-by-full-log-replay-not-snapshot-and-ack-rises-before-they-finish), and note how `GRAPH_COPIES=3` is enabled since compose does not run `venus-graph serve` ([L1](#l1-loopback-graph-nodes-are-hard-coded-and-graph_copies-is-unvalidated)).
- [plan.md step 13](./plan.md#13-step-graph-copies) "Open follow-up": link to [M4](#m4-a-rebuild-stopped-by-node-is-down-strands-the-copy-failed) once resolved.

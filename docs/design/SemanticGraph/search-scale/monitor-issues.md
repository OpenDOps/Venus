# Monitor step review

This review covers the code that [plan.md](./plan.md#11-step-monitor) step 11 added: the monitor, the writers' reaction to node states, the position sweep, and pool health (2026-12-03). The code is in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs), `reload_nodes`, `watch_nodes`, and `sweep` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `Writer::sweep_positions_except` in [writer.rs](../../../../crates/surrealastic/src/writer.rs), the node, position, and health statements in [store.rs](../../../../crates/surrealastic/src/store.rs), and `serve` and `holder_name` in [project.rs](../../../../crates/venus-graph/src/project.rs). The rules are in [scale.md — failure detection](../scale.md#failure-detection).

All six step 11 scenarios pass (`cargo test -p venus-graph --test monitor`). The issues below are gaps those scenarios do not reach. H1–H3 and M1 were fixed during the review, and M2–M6 and L1–L3 after it. The rest are still open.

Code is referenced by function name, because line numbers move.

**Progress (2026-12-03).** 🟢 **Done**: H1, H2, H3, M1, M2, M3, M4, M5, M6, L1, L2, L3, T1, T2, T3, T4, T5. Every item is done. Other tests to tighten are scheduled in [test-hardening](./test-hardening.md).

| # | Severity | Issue | Kind | Status |
| --- | --- | --- | --- | --- |
| [H1](#h1-slow-maintenance-reads-make-a-healthy-node-miss-probes) | High | Slow maintenance reads make a healthy node miss probes | Correctness | 🟢 **Done** |
| [H2](#h2-two-serve-containers-share-one-holder-name) | High | Two `serve` containers share one holder name | Correctness | 🟢 **Done** |
| [H3](#h3-the-sweep-stalls-the-probe-loop) | High | The sweep stalls the probe loop | Latency | 🟢 **Done** |
| [M1](#m1-a-swept-position-could-stand-in-for-a-wiped-copy) | Medium | A swept position could stand in for a wiped copy | Coverage | 🟢 **Done** |
| [M2](#m2-one-postgres-listener-per-workspace) | Medium | One Postgres listener per workspace | Scale | 🟢 **Done** |
| [M3](#m3-a-down-reaction-waits-behind-a-refill) | Medium | A `down` reaction waits behind a refill | Latency | 🟢 **Done** |
| [M4](#m4-the-replacement-delay-restarts-with-every-writer) | Medium | The replacement delay restarts with every writer | Correctness (step 12) | 🟢 **Done** |
| [M5](#m5-a-copy-mid-catch-up-still-gets-entries-after-its-node-goes-down) | Medium | A copy mid-catch-up still gets entries after its node goes `down` | Correctness | 🟢 **Done** |
| [M6](#m6-a-stale-down-blocks-recovery-when-no-monitor-runs) | Medium | A stale `down` blocks recovery when no monitor runs | Correctness | 🟢 **Done** |
| [L1](#l1-pool-health-is-two-queries-per-set) | Low | Pool health is two queries per set | Latency | 🟢 **Done** |
| [L2](#l2-the-sweep-never-forgets-a-set) | Low | The sweep never forgets a set | Memory | 🟢 **Done** |
| [L3](#l3-serve-no-longer-exits-without-a-writer-lease) | Low | `serve` no longer exits without a writer lease | Behavior change | 🟢 **Done** |
| [T1](#t1-monitor-does-not-prove-the-reaction-to-down) | Test | Monitor does not prove the reaction to `down` | Coverage | 🟢 **Done** |
| [T2](#t2-suspect-does-not-prove-the-router-preference) | Test | Suspect does not prove the router preference | Coverage | 🟢 **Done** |
| [T3](#t3-sweep-covers-only-a-copy-that-was-not-written) | Test | Sweep covers only a copy that was not written | Coverage | 🟢 **Done** |
| [T4](#t4-fresh-words-can-read-behind-instead-of-timeout) | Test | `fresh_words` can read `behind` instead of `timeout` | Flaky | 🟢 **Done** |
| [T5](#t5-spread-sits-on-its-60-bound) | Test | `spread` sits on its 60 % bound | Flaky | 🟢 **Done** |

## Fix order

1. ~~**M5** then **M6.**~~ Done.
2. ~~**M4.**~~ Done.
3. ~~**M3** then **M2.**~~ Done.
4. ~~**T1**, **T2**, **T3**, **T4**, **T5.**~~ Done. Tighten the scenarios so each one proves its own rule.
5. ~~**L1**, **L2**, **L3.**~~ Done.

---

## H1. Slow maintenance reads make a healthy node miss probes

**Severity:** High. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `probe_node` read `_repl:state` through `Cluster::maint_json`. That connection is shared with refill page reads, row checks, and the sweep, and it runs one statement at a time with a 400 ms bound. A long refill read on a healthy node made probes miss: 3 misses gave `suspect`, and 10 s of misses gave `down`. Writers then marked its copies `lagging`, and step 12 would start replacing it. A failed probe also dropped the connection, so the next probe had to dial and sign in within the same 400 ms. A node behind TLS might never manage that, and so never return to `up`.

**Fix.** The monitor keeps its own connection per node (`Conns` in `monitor.rs`). Dialing and signing in are bounded by `PROBE_CONNECT` (2 s). The one-row read is bounded by `PROBE_READ` (400 ms). A connection that fails is dropped, and the next probe dials again.

**Test.** `layout_live`: `the_monitor_probe_keeps_its_own_socket`. Every maintenance read on :28731 outlives its bound, the monitor keeps probing, and :28731 stays `up`.

## H2. Two `serve` containers share one holder name

**Severity:** High. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** The holder was `venus-graph-{pid}`. In a container that is usually pid 1, so two `serve` containers were both `venus-graph-1`. `claim_lease` treats the same holder as a renewal, so both held `monitor` at once, against "never two monitors". The writer leases (`writer:{ws}`) already had the same flaw from step 6.

**Fix.** `holder_name` uses `VENUS_GRAPH_HOLDER` when it is set. Otherwise it builds the name from the host, the pid, and the start time in nanoseconds. A restarted container that keeps its hostname still gets a new name.

**Test.** Unit tests `configured_name_wins` and `same_pid_other_host` in `project.rs`.

## H3. The sweep stalls the probe loop

**Severity:** High. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** The sweep ran inside the layout's probe task and read copies one at a time. Each copy that did not answer cost the 400 ms bound plus a redial. With a node down, a large wiki lost probe ticks every 30 s, which delayed the catch-up the probe drives. It also read copies the monitor already called `down`.

**Fix.** The sweep has its own task (`Layout::sweep`). It leaves out copies on nodes the monitor calls `down`, and `sweep_positions_except` reads every remaining copy at once.

**Test.** `layout_live`: `the_sweep_reads_at_once_and_skips_down_nodes`. Two slow copies cost one read bound (< 750 ms). Once :28731 is `down`, the sweep finishes in < 300 ms.

## M1. A swept position could stand in for a wiped copy

**Severity:** Medium. **Status:** 🟢 Done (test only). [Back to summary](#monitor-step-review)

**Risk.** When a copy does not answer a claim, the claim takes its position from `repl_copy.applied_lsn` (`load_set`). Before step 11 that column was always 0. The sweep now stores real positions. Suppose a copy's volume is wiped while it is away. It could then be taken to hold everything up to the stored position, and be used as a catch-up source or replayed from there.

**Result.** Catch-up reads the target's own `_repl:state`, so the stored position is not trusted. No code change was needed.

**Test.** `recover`: `a_swept_position_does_not_stand_in_for_a_wiped_copy`. The sweep stores :28732 at 3. The copy is then wiped and is silent at the next claim. After it answers it reaches 4 with the same rows as :28731, and the next sweep stores 4.

## M2. One Postgres listener per workspace

**Severity:** Medium. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `watch_nodes` ran once per `Layout`, and each one opened its own `PgListener` connection. Every `NOTIFY repl_map` made each layout run `SELECT … FROM repl_node`, and copy-state writes send notices too. With N workspaces in one process, that was N extra Postgres connections and N queries per change. The router kept a listener of its own as well.

**Fix.** Each `Cluster` has one listener (`run_map_watch`), started by its first subscriber. It publishes two `watch` channels: `map_notices`, a count of notices that the router reloads its map on, and `node_snapshots`, the `repl_node` rows read once per notice (and every `REPL_MAP_RELOAD_MS`). Every layout applies the snapshot (`apply_nodes`) and queries nothing itself. A reconnect counts as one notice, since notices sent while no listener was up are lost. The router's timed reload keeps its own deadline: a first version restarted it on every notice, so with notices blocked (`query`'s Map reload scenario) the timed reload never came.

**Test.** `layout_live`: `layouts_share_one_listener`. Two layouts and a router open one listener. One `down` and the two copy writes it causes cost at most 3 node reads for the whole process, and both layouts see the change.

## M3. A `down` reaction waits behind a refill

**Severity:** Medium. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** When a node came back `up`, `reload_nodes` ran `probe_all` inside the listener task. `probe_set` can run a whole trimmed-shard refill inline (`refill_trimmed`). While it did, the listener did not read notices, so a later `down` was handled only after the refill ended. Meanwhile entries kept going to that node's copies, and catch-up kept starting.

**Fix.** `apply_nodes` only wakes the probe task (`Inner.kick`, a `Notify`). The probe task waits on its timer or on that, whichever comes first, and runs the round itself.

**Test.** `layout_live`: `a_held_probe_round_does_not_delay_a_down`. A fault hook (`hold_probe`) holds every probe round at its start, as a long refill would. :28732 goes `suspect` then `up`, which wakes the probe task into the held round. A `down` right after still marks its copy `lagging` within 2 s. When the old behaviour (the watch runs the round) is put back, the test fails.

## M4. The replacement delay restarts with every writer

**Severity:** Medium (step 12). **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `Layout::down_for` counted from when this process first saw `down`, kept in memory (`down_since`). A writer takeover, or a restart, started the delay again. A node could then stay `down` for longer than `REPL_REALLOCATE_DELAY_MS` without getting a replacement.

**Fix.** `reload_nodes` reads `store::load_node_ages`: each node's state and its age since `repl_node.state_at`, measured on Postgres's clock. `down_since` is set from that age on every reload, so every process and every new writer sees the same time down.

**Test.** `layout_live`: `the_down_time_comes_from_state_at`. With `state_at` 45 s back, a layout opened afterwards reports at least 44 s down, and `None` once the row is `up` again.

## M5. A copy mid-catch-up still gets entries after its node goes `down`

**Severity:** Medium. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `mark_down` set the copy to `lagging`. A copy that had a catch-up job on its lane (`CopyRt.catching`) was still a write target: live entries queued behind the job. The job could finish and set the copy back to `in_sync`. This only mattered when the node was marked `down` while it still answered, for example after a monitor misread. But it broke the rule that a `down` node's copies get nothing.

**Fix.** The writer keeps the nodes the layout calls `down` (`Mover.down`, set by `Writer::set_down_nodes` from `publish_down`). A live entry is not sent to a copy on one of them, even one with a catch-up running. A catch-up job checks the set before each batch and stops with `node … is down`. `finish` leaves a copy whose node is `down` as `lagging`.

**Test.** `layout_live`: `a_catch_up_stops_when_its_node_goes_down`. :28732 is marked `down` while its catch-up send is held (batch 1). After the hold clears, the copy stops one entry past where it was and stays `lagging`. Back `up`, it reaches the head. Without the fix the job ran to the head (1 → 5 of 6).

## M6. A stale `down` blocks recovery when no monitor runs

**Severity:** Medium. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** Before step 11, the layout's own TCP probe brought a returning node's copies back. After it, `probe_set` and `Layout::catch_up` skipped a node while `repl_node.state` was `down`, and only a monitor wrote `up`. Code that used `surrealastic::Layout` without a monitor kept those copies `lagging` for as long as the row said `down`.

**Fix.** The layout's probe records since when it has reached each node without a miss (`reach_since`). A node whose row says `down`, but which this probe has reached for `REPL_DOWN_MS` in a row *since the row turned `down`* (the later of `reach_since` and `state_at`), is treated as up: it leaves the writer's `down` set (`publish_down` runs after each probe round), and the next tick catches its copies up. The row is not rewritten: node state still belongs to the monitor. A monitor that is running corrects the row within its own `REPL_DOWN_MS` anyway.

**Test.** `layout_live`: `a_stale_down_row_gives_way_to_the_layout_probe`. With no monitor, and after the probe has already reached :28732 for longer than `REPL_DOWN_MS`, its row is written `down` while it answers. That earlier reach does not count: the copy still goes `lagging`. A first version counted it, and the new `down` was overruled at once; the step 11 Down skips scenario caught that. Its copy goes `lagging`, comes back `in_sync` no sooner than about `REPL_DOWN_MS` later with the row still `down`, and matches :28731's position.

## L1. Pool health is two queries per set

**Severity:** Low. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `store::pool_health` called `load_set` and `load_copies` for every set in the pool.

**Fix.** One query: `repl_set` left-joined to `repl_copy` and `repl_node`, grouped by set, counting in-sync copies on `up` nodes. `worst_health` folds the sets.

**Test.** Unit test `worst_wins` in `store.rs`. The live green, yellow, and red checks of the step 11 Health scenario (`venus-graph --test monitor`) run on the new query.

## L2. The sweep never forgets a set

**Severity:** Low. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `Writer.swept` kept one entry per `(set, node)` and never removed any. Sets of an old epoch (H7 of the recover review) and copies that moved (step 12) stayed in it for the life of the writer.

**Fix.** Each sweep takes the old map and keeps only the copies it sweeps now. A copy it skips (its node is `down`) is dropped, so when the node returns it is read, not taken from memory.

**Test.** `layout_live`: `the_sweep_forgets_copies_it_no_longer_sweeps`. 3 copies are remembered, 2 while :28732 is `down`, and 3 again once it is `up`.

## L3. `serve` no longer exits without a writer lease

**Severity:** Low. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

`main.rs` used to return when it held no `writer:{ws}` lease. It now keeps running, so it can take `monitor` over and keep routing reads. A script or supervisor that relied on the early exit would now see a process that never ends. None was found in the repo.

**Fix.** Documented in [README — running `venus-graph serve`](./README.md#running-venus-graph-serve), with the variables (`VENUS_GRAPH_HOLDER` included), how it stops, and who writes node states.

## T1. Monitor does not prove the reaction to `down`

**Severity:** Test. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** In the Monitor scenario the stopped node's copies went `lagging` because the layout's own TCP probe failed, before the monitor wrote `down`. The writer's reaction to `down` was only proven by Down skips, which writes the row by hand.

**Fix.** The `monitor` test runs the layout and router on a cluster whose own probe waits an hour (`layout_config`), and the monitors on a second cluster with the 1 s probe. From `suspect` until `down`, the scenario polls the copies on :28732 and requires `in_sync` every time. `lagging` after `down` is then the writer's reaction. A node change still wakes the layout's probe (M3), so recovery after `up` is unchanged.

**Related fix.** This exposed a gap in M6: the layout's reach record cleared only on a failed probe, so with the probe idle an old reach counted, and `REPL_DOWN_MS` after `down` a stopped node would have been treated as up. A reach now counts only if its last probe is recent (within twice `REPL_PROBE_MS`, at least 2 s).


## T2. Suspect does not prove the router preference

**Severity:** Test. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** While :28732 was paused, its copies were already `lagging`, so reads going to :28731 followed from copy state, not from the router's preference for copies off `suspect` nodes.

**Fix.** With the layout's own probe idle (T1) and no write during the pause, :28732's copies stay `in_sync`, and the scenario checks that they do. Once the node is `suspect`, it waits for the router to list only :28731 for both shards, sends 20 reads and a search, and requires the router's hit count on :28732 not to move.


## T3. Sweep covers only a copy that was not written

**Severity:** Test. **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** The scenario reset `applied_lsn` and waited for the copy's own `_repl:state` to come back. The other branch, a copy written since the last sweep storing the position from its write replies without a read, was not tested.

**Fix.** `layout_live`: `the_sweep_stores_a_written_copy_without_reading_it`. Maintenance reads on :28731 outlive their bound, three writes land, and sweeps run until the stored position reaches the head. Only the written branch can store it. With that branch disabled, the test fails (`1 -> 1, head 4`).


## T4. `fresh_words` can read `behind` instead of `timeout`

**Severity:** Test (flaky). **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `query_live` failed once at `fresh_words` (`[PartialShard { shard: 0, reason: "behind" }]`). With both search nodes paused, the write to the paused shard can mark its copies `lagging` before the read. The router then finds no in-sync copy and reports `behind`. The rule allows that outcome too, so the test was racing between two valid answers.

**Fix.** New test hook `Router::freeze_map`: the router keeps its cached map, ignoring notices and the timed reload. The scenario freezes it around the paused write and read, so the read always meets copies the map calls `in_sync` that do not answer (`timeout`). Passed 3 runs out of 3.


## T5. `spread` sits on its 60 % bound

**Severity:** Test (flaky). **Status:** 🟢 Done. [Back to summary](#monitor-step-review)

**Was.** `query_live` failed once at `spread` with `Spread 601 399`. 1000 reads of one shard should split within 40–60 %. The choice follows each copy's observed latency, so early samples taken under a brief slowdown could push the split past 60 %.

**Fix.** 200 warm-up reads first, then the 1000 counted reads (hits minus the warm-up's). The 40–60 % bound is the plan's rule and is unchanged. Passed 3 runs out of 3.

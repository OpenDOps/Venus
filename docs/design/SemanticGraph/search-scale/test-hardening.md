# Test hardening

This is a schedule for the live suites of the search cluster: `surrealastic` (`live`, `layout_live`, `recover`) and `venus-graph` (`query`, `monitor`, `project`). It lists tests whose pass or fail can depend on timing instead of on the rule they check, and how to make each one deterministic. It comes from a scan of every timing assertion and every fixed sleep longer than 100 ms (2026-12-03), plus the failures seen while building steps 10 and 11.

A test belongs here when one of these is true:

- **Sleep-as-wait.** It sleeps a fixed time, then asserts that something happened. A slow machine fails it.
- **Sleep-as-proof.** It sleeps a fixed time, then asserts that something did not happen. A slow machine passes it even when the code is wrong, so it can hide a bug.
- **Wall clock.** It asserts that `elapsed()` is under a bound, under load from the other containers, or inside a window.
- **Race.** Two outcomes are both allowed by the rule, and the test asserts one of them.
- **Statistics.** It asserts a share or a count that depends on latency.

Code is referenced by test name, because line numbers move.

**Progress (2026-12-04).** 🟢 **Done**: F1, F2, F3, F4, E3. Scheduled: S1–S8, P1–P6, W1–W9, E1, E2.

## Fix rules

1. **Wait on the event, not on the clock.** Use `until` / `wait_for` with a deadline that is generous (the rule's own bound plus a margin), not a sleep.
2. **Prove "did not happen" with a hook.** A counter that a test hook bumps (`sends_to`, `snapshots`, `hold_sends`, `probe_waiting`) is read after a point the code is known to have passed. A `hold_*` hook parks the code at that point, rather than a sleep after which "it would have happened by now".
3. **Pin the branch under test.** When the rule allows two outcomes, set the state that picks one: `Router::freeze_map`, `hold_probe`, `HoldSend`, a probe interval of one hour.
4. **Keep the rule's bound, add a margin for the machine.** A wall-clock bound that is part of the rule (2 s `partial`, one shard timeout) stays. A bound that is only "fast enough" becomes the rule's bound times 2.
5. **Warm up before measuring a share.**
6. **Every fix gets a check that it can fail:** break the code for one run and see the test fail, as the monitor review fixes did.

## Fixed

| # | Test | Kind | Fix | Status |
| --- | --- | --- | --- | --- |
| F1 | `layout_live`: `read_timeout` | Race | The layout's probe could mark both copies down before the read, giving `behind` not `timeout`. The probe runs once an hour in that test. | 🟢 **Done** |
| F2 | `query`: `fresh_words` (both paused) | Race | `Router::freeze_map` keeps the copies `in_sync` in the router's map for the read, so it always meets copies that do not answer ([monitor T4](./monitor-issues.md#t4-fresh-words-can-read-behind-instead-of-timeout)). | 🟢 **Done** |
| F3 | `query`: `spread` | Statistics | 200 warm-up reads before the 1 000 counted ones ([monitor T5](./monitor-issues.md#t5-spread-sits-on-its-60-bound)). | 🟢 **Done** |
| F4 | `live`: `one_copy_down` | Stale | It expected a write right after a claim that missed the stopped copy. Since recover-5 H5 and review D8 that copy is unseen, and writes are refused (`unseen copy`) until `REPL_DOWN_MS`. The test now sets `down` to 1 s, requires the refusal to say `unseen`, and retries until the write lands. It was never seen failing because `live` was not in the runs (E3). | 🟢 **Done** |

## Scheduled

### Sleep-as-proof (can hide a bug)

These pass on a slow machine even when the code is wrong. Highest priority.

| # | Test | Now | Fix |
| --- | --- | --- | --- |
| P1 | `recover`: `version_mismatch`, `rejected_after_rebuild` | Sleep 400 ms, then `sends_to` unchanged. | Write one more entry and wait for it on :28731 (`applied`), then check `sends_to`. The writer has issued past the point where a send would have gone. |
| P2 | `recover`: `an_inherited_version_failure_is_left` | Sleep 1 s after two writes, then state, snapshots, and sends unchanged. | Wait until both writes are applied on :28731 and the probe has run once (`probe_now`), then check. |
| P3 | `recover`: `the_build_cap_holds_across_processes` | Sleep 1.5 s, then the second process ran no snapshot. | Hook: the second job reports when it is waiting for a build slot (`builds_waiting`), then assert no snapshot. |
| P4 | `layout_live`: `two_rebuilds_of_one_copy_take_turns` | Sleep 1.5 s after the switch hold, then the peak is 1. | Same hook as P3: wait until the second rebuild waits on the copy lock, then read the peak. |
| P5 | `layout_live`: `replay_skips_a_failed_copy` | Sleep 1 s, then the failed copy lacks the row. | Wait until the replay has finished on :28731 (cursor at the commit), then check :28732. |
| P6 | `live`: `ack_policy` (ack 2 while paused) | `select!` with a 400 ms sleep: ack 2 has not returned. | Keep it (a write that waits forever cannot be awaited), but first wait until `sends_to` for the paused copy has grown, so the write is known to be in flight to it before the 400 ms starts. |

### Sleep-as-wait (fails on a slow machine)

| # | Test | Now | Fix |
| --- | --- | --- | --- |
| S1 | `recover`: `an_unseen_copy_stops_blocking_after_down`, `a_swept_position_does_not_stand_in_for_a_wiped_copy` | Sleep 1.2 s with `down` = 1 s, then write. A 200 ms margin. | Retry the write until it returns `Ok` within `down` × 3. Check it was refused (`unseen`) before `down`, as the first test already does. |
| S2 | `recover`: `a_failed_renew_is_retried` | Sleep 2.5 s for a 2 s lease to lapse. | Wait until `lease_until` in Postgres is in the past (poll `repl_lease`), then write. |
| S3 | `live`: `renew_lost` | Sleep 1.5 s after the password change. | Wait until the writer reports `stopped` (or its renew fails once, via a counter), then write. |
| S4 | `layout_live`: `one_in_flight_with_catch_up` | Fixed timeline: 0.5 s, pause 1.5 s, 3 s. | Pause after the first N writes have landed (count), unpause after :28732's copy is `lagging`, stop after the catch-up job has started (`is_catching`). |
| S5 | `layout_live`: `write_path_does_not_dial` | Sleep 500 ms before the timed writes. | Wait for the probe tick it waits for via `tcp_probes` counts. |
| S6 | `live`: `tls` | Sleep 500 ms. | Wait for the port and the first good `node_ready`. |
| S7 | `layout_live`: `the_monitor_probe_keeps_its_own_socket` | Sleep 2.5 s, then `probes` ≥ 5 and :28731 `up`. | Wait until `probes` has grown by 5, then check the state. On a slow machine the check stays correct, only slower. |
| S8 | `layout_live`: `a_stale_down_row_gives_way_to_the_layout_probe` | Sleep 2.5 s so the probe has reached the node longer than `REPL_DOWN_MS`. | Wait on a hook that reports the reach age of a node (`reach_for(node)`) ≥ `down`. |

### Wall clock

Keep the rule's own bound. Widen only where the bound is "fast enough", and say so in the test.

| # | Test | Bound | Rule bound? | Fix |
| --- | --- | --- | --- | --- |
| W1 | `query`: `partial` (two windows), `fresh_words` | 1.5–2.5 s | Yes: one shard timeout (2 s). | Keep. Run the timed read with the router warmed (no dial inside the window). |
| W2 | `query`: `hedge` | < 1 s | Partly: hedge after p95. | Assert `hedges` + 1 (the rule), and the bound as shard timeout (2 s). |
| W3 | `query`: `short_cursor`, `cancel_releases` | < 1.5 s | No. | Shard timeout (2 s) plus margin, or a counter that the cancelled read released its slot. |
| W4 | `query`: `one_doc` | < 3.5 s | No. | Count the shards read (one) instead of the time. |
| W5 | `query`: `hedge_error_keeps_primary`, `failover_only` | ≥ 250 ms, ≥ 400 ms | Lower bounds: the second copy waited. | Keep; lower bounds do not flake under load. |
| W6 | `live`: `lag_max`, `ack_policy` | < 15 s, < 5 s | No. | Keep (very loose); check `sends`. |
| W7 | `recover`: `the_fill_reads_the_reference`, `a_down_node_does_not_hold_the_claim` | < 6 s, < 2 s | The second is the M3 rule (no wait on a down node). | Keep the 2 s with `block_state_hits` = 0 as the proof; the time is secondary. |
| W8 | `layout_live`: `refill_applies_commits_after_l0`, `read_timeout`, `a_held_probe_round_does_not_delay_a_down` | < 3 s, < 4 s, < 2 s | The last is the M3 rule. | Keep; each already has a hook that pins the state. |
| W9 | `monitor`: Monitor (`suspect` ≥ 2 probes, `down` ≥ `REPL_DOWN_MS` − 1 probe), One monitor (≤ lease + 2 probes) | Rule bounds. | Yes. | Keep. The lower bounds are the rule. The upper bounds come from `wait_*` deadlines with margin. |

### Environment

| # | Problem | Fix |
| --- | --- | --- |
| E1 | macOS stalls a new test binary in `_dyld_start` for about a minute (syspolicyd). A suite's first test can lose its deadline. | Build with `--no-run` first. Gate deadlines start after `world()` is ready. |
| E2 | `docker compose up` reports `unhealthy` after a container restart in another test. | Done in the helpers (`wait_healthy`, retries). Keep them in every new file that copies them, or move them to one shared test crate. |
| E3 | `surrealastic/tests/live.rs` was not in the step 10 and 11 suite commands, so its failures went unseen (F4). | 🟢 Done: it is in the step 11 "How" line and in every full run. |

## Order

1. **P1–P6.** They can pass while the code is wrong.
2. **S1, S2, S8.** Their margins are the smallest (200–500 ms).
3. Run every suite five times and add what fails here.
4. **S3–S7**, then **W2–W4.**
5. Move the copied docker and Postgres helpers into one test-support crate (E2).

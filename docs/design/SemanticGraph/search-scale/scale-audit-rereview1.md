# Search cluster audit: rereview of the follow-up issues

Rereview of the nine issues wave 14 of [scale-audit.md](./scale-audit.md) held for a follow-up review: M27, M28, M29, M30, M31, M32, L24, L26, L28. Date: 2026-12-23. Base: `sg-search-cluster` at `167b3e76`. The implement-fixes run of the audit stays paused for the gateway's weekly limit (resets 2026-12-25 14:09:30); this rereview does not stop it, and a resume reads the audit as it stands after this file.

**Method.** Each issue was re-read against the current code and against the rule register (`.review-work/scale-audit/01-rules.md`, levels present: design, subplan, plan, readme). A finding whose fix restores a written rule, and whose shape is the only one that rule allows, needs no decision. A finding whose recommended option adds a sentence the design does not yet have is a decision, gated C1–C7. An auto-takeable decision is taken here with its recommended option. A needs-human decision, and every issue that follows it, stays in this file.

**Result.** Two decisions, both auto-takeable, both taken: [D20](./scale-audit.md#d20-when-a-shard-waits-in-rebuild_waiting-what-health-does-the-set-report) (M27) and [D21](./scale-audit.md#d21-what-bounds-a-send-or-a-read-on-an-already-open-socket) (M32). Seven issues need no decision: M28, M29, M30, M31, L24, L26, L28. All nine issues now sit in the audit, with a Fix the run can brief, and each is on a related wave. No decision and no issue stays open in this file.

## Decisions

| # | Question | Recommended | Issue | Verdict | Status |
| --- | --- | --- | --- | --- | --- |
| [D20](#d20-when-a-shard-waits-in-rebuild_waiting-what-health-does-the-set-report) | When a shard waits in `rebuild_waiting`, what health does the set report? | Yellow, with the reason, as a parked shard is | [M27](./scale-audit.md#m27-a-shard-waiting-in-rebuild_waiting-is-not-a-health-signal) | auto-takeable | 🟢 Taken (auto) |
| [D21](#d21-what-bounds-a-send-or-a-read-on-an-already-open-socket) | What bounds a send or a read on an already-open socket? | The 8 s bound a lane send and a dial already use | [M32](./scale-audit.md#m32-reads-and-writes-on-an-open-socket-to-a-paused-node-are-unbounded) | auto-takeable | 🟢 Taken (auto) |

### D20. When a shard waits in `rebuild_waiting`, what health does the set report?

**In one sentence.** A shard whose queue rebuild cannot finish makes the set yellow, with the reason, the same way a parked commit does; health returns when the rebuild lands.

**Surrounding context.** `rebuild_queue` at open, and `rebuild_waiting_shard` on the pump, record a shard whose queue could not be rebuilt. The shard answers `behind`. `store::pool_health` reads `in_sync` copies on `up` nodes and the parked reason. It does not read `rebuild_waiting`. The health table says Yellow when some sets have fewer than `copies`, or a shard holds a parked commit (R86, D6). A waiting rebuild is the same kind of degraded-but-acking state: writes to the commit set can still ack, and word search lacks that shard until the rebuild lands.

**Options.**

- **Yellow, with the reason (recommended).** The probe reports the wait the way it reports a parked shard. The reason clears when the rebuild lands. *Trade-off:* health gains a reason the probe must clear.
- **Red.** Treat the wait as a set that cannot ack. *Trade-off:* red means writes wait; a waiting shard still acks the commit set.
- **Leave the wait in the log.** Health stays as the copy counts left it. *Trade-off:* an operator watching health does not see a shard that answers `behind`.

**What each option touches.** o1: adds to R86 and R58, the same addition D6 made for a parked commit; amends nothing at level 1. o2: contradicts R58 (red is a set that cannot ack). o3: leaves R86 unrestated for this wait.

**Auto-take verdict:** auto-takeable — o1 adds to R86 the way D6 added a parked commit; no interface, ownership, or model change; compatible with D6. Evidence: R58, R86; static read of `pool_health`, `parked_health`, `rebuild_waiting`. Amendments: none at level 1; the health table gains one clause.

**Taken (2026-12-23, auto).** Yellow, with the reason. Closed: red, and leaving the wait in the log.

### D21. What bounds a send or a read on an already-open socket?

**In one sentence.** A send and a maintenance read on a socket that is already open use the 8 s bound a lane send and a dial already use.

**Surrounding context.** L8 bounded the dial at 8 s, the same bound `LaneCopy::send` uses after the gate. The SDK's `query_timeout` does not reach the WebSocket engine. `run_body`, a catch-up's `state_of`, and `log_sizes` still wait without a bound on an open socket. Other bounds already in the code are `PROBE_DIAL` (400 ms) and `IO_TIMEOUT` (120 s, the HTTP path). Reusing 8 s adds no knob.

**Options.**

- **8 s, the send and dial bound (recommended).** A node that would answer a send in time is never declared unanswered. *Trade-off:* a slow but live node can hit the bound and be treated as a miss, as a send already can.
- **400 ms, the probe bound.** *Trade-off:* L8 measured loopback accepts of 0.9–1.9 s; a 400 ms bound marked such copies refused.
- **120 s, the HTTP I/O bound.** *Trade-off:* a paused node holds a catch-up or a refill for two minutes.

**What each option touches.** o1: restores the timeout model L8 and the write path already state (a lane's timeout starts when its query is sent); adds the same bound to the maintenance reads and to `run_body`; no new knob (C5). o2: contradicts L8's recorded reason for 8 s. o3: leaves a paused node holding the job.

**Auto-take verdict:** auto-takeable — o1 reuses the 8 s bound already chosen for this socket class; no new operator concept; compatible with D4 and L8. Evidence: L8's record; static read of `run_body`, `state_of`, `log_sizes`, `LaneCopy::send`. Amendments: scale.md records that `query_timeout` does not reach the WebSocket engine, and that an open-socket send or read uses this bound.

**Taken (2026-12-23, auto).** 8 s. Closed: 400 ms, and 120 s.

## Revalidation

Each issue was confirmed in the code on 2026-12-23. None was dropped.

| Issue | Confirmed | Decision | Moved to |
| --- | --- | --- | --- |
| M27 | `pool_health` counts `in_sync` on `up` and the parked reason. `rebuild_waiting` is in-memory on the layout and is not a health input. | D20 taken (auto) | wave 9 |
| M28 | `admit_unseen` calls `catch_up_copy` for a copy behind the head. `Mover::start` bails `unseen copy` while `set.unseen` still holds that node. `unseen` is cleared only after that loop. | none: restores R17 | wave 10 |
| M29 | `Layout::drop` now sets stop and aborts the layout's own tasks. Writer lanes are `spawn_lane` tasks, not in `Layout.tasks`. `Writer::drop` sets `stopped` and aborts renew; a lane ends when its channel closes, after the job in hand. The write gate skips `copy.state != "in_sync"`. A copy that turns `lagging` between a read and the gate is skipped, which is the write path: a lagging copy gets no live entries. | none: the drop half restores D10; the lagging skip is the written rule | wave 9 |
| M30 | `Mover::start`'s no-source fallback logs a `replay_tail` error, then returns `(head, Ok(head))`, so `finish` marks the copy `in_sync`. `catch_up` at `applied >= job.to` returns `Ok` even at 0. | none: a failed replay is not `in_sync` | wave 9 |
| M31 | `finish` sets `in_sync` in memory and in Postgres, then calls `rederive_head_boxed` when the copy is above the head. `rederive_head` reads every non-survivor copy, including copies of `down` nodes. | none: restores R24 and M25's exclusion | wave 11 |
| M32 | `LaneCopy::send` bounds the body phase at 8 s. `run_body`, `state_of`, and `log_sizes` have no timeout. | D21 taken (auto) | wave 9 |
| L24 | `add_joining_copy` inserts with `database` unset, so the copy serves the set's own name until a snapshot switches it. Catch-up snapshots a `joining` copy at 0 when the source is past 0 (D13). A set with an empty log serving its own name is the rejoin test's own allowance. The gap is a joining fill that skips that snapshot while the source is past 0, including a shard fill that falls through the no-source path onto the live name. | none: restores D13, R47, R14 | wave 10 |
| L26 | `guard::script` refuses a non-identifier and a `BOUND_BY_THE_GUARD` name at the send (M13). The builder names parameters `p<n>`. `accept_sql` does not check parameter names. | none: strengthens R11 | wave 4 |
| L28 | `requeue` merges `dirty_doc_ids`. `claim_sha_job` leaves a row that names docs. The audit scope already says `serve` consuming rows without reading markdown is by design, and the extraction board is next. | none: document what a re-queue leaves; projection stays the next board's | wave 15 |

## Needs-human

None. No recommended option rewrites a level-1 rule, pre-empts an open decision, or moves the architecture. No issue stays in this file.

## Gate notes

C7 asks for a confirmed experiment or a restored rule. M28, M30, M31, L24, and the drop half of M29 restore written rules; the control flow is the evidence. D20 and D21 add a health clause and a timeout the design already uses on the same sockets; the static read of the named functions is the evidence, and each alternative's cost is written above. No experiment was run in this rereview: the checkout was not edited, and the paused run's worktrees were not touched.

Matrices: `.review-work/scale-audit/05-decisions.md` (rereview section).

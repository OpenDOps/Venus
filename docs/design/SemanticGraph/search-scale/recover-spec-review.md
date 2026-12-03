# Recover spec review

This review is the reaudit [recover.md](./recover.md#summary) asks for before step 11. It reads the recovery rules as one design: [scale.md](../scale.md) (guarded write, catch-up, snapshot, takeover, divergence, retention, layout refill), [recover.md](./recover.md) steps 1–9, and [divergence.md](./divergence.md). It lists rules that contradict each other, cases no rule covers, and places where the rule is wrong once the other steps run at the same time. Each issue has an example, a proposed fix, the trade-offs of that fix, and, where the spec has more than one reasonable answer, a decision to make.

Code is referenced by function name in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and [layout.rs](../../../../crates/surrealastic/src/layout.rs). Issues marked **Live** happen with the defaults `venus-graph serve` runs today. **Latent** issues need a later step: three graph copies (step 13), graph trimming (step 14), or the monitor (step 11).

Revalidated 2026-12-02 against the code. M4 is corrected: the in-process rederive exists, and the spec text is what is stale. H1 grew a second case (a refilled copy trips the same prefix check). M10, M11, L7, and L8 are new. H8 and M12 were found while closing H3, and H9 while closing H6; all three are new.

**Progress (2026-12-02).** 🟢 **Done**: H1, H2, H3, H4, H5, H6, H7, H8, H9, H10, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10, M11, M12, M13, M14, L1, L2, L3, L4, L5, L6, L7, L8. 🟢 **Taken**: D1, D2, D3, D4, D5, D6, D7, D8, D9, D10, D11, D12, D13, D14, D15, D16. Every issue and decision is done.

| # | Severity | Issue | When | Decision | Status |
| --- | --- | --- | --- | --- | --- |
| [H1](#h1-a-behind-shard-copy-is-failed-at-claim-once-its-log-is-trimmed) | High | A behind shard copy is `failed` at claim once its log is trimmed | Live | [D1](#d1-only-behind-on-a-trimmed-log) | 🟢 **Done** |
| [H2](#h2-snapshot-and-refill-skip-the-fence) | High | Snapshot and refill skip the fence | Live | [D2](#d2-how-a-rebuild-is-fenced-and-staged) | 🟢 **Done** |
| [H3](#h3-a-rebuild-in-progress-looks-current-or-reads-empty) | High | A rebuild in progress looks current, or reads empty | Live | [D2](#d2-how-a-rebuild-is-fenced-and-staged), [D3](#d3-reads-while-a-shard-is-refilled) | 🟢 **Done** |
| [H4](#h4-commit-set-retention-deletes-the-shard-queue) | High | Commit-set retention deletes the shard queue | Latent (graph trim) | [D4](#d4-the-floor-for-_layout_commit) | 🟢 **Done** |
| [H5](#h5-refill-reads-l0-the-items-and-the-tail-from-different-copies) | High | Refill reads `L0`, the items, and the tail from different copies | Latent (step 13) | [D5](#d5-what-a-shard-cursor-names) | 🟢 **Done** |
| [H6](#h6-a-refill-races-the-live-apply-of-its-shard) | High | A refill races the live apply of its shard | Live | — | 🟢 **Done** |
| [H7](#h7-a-rebuilt-commit-set-restarts-its-lsn-and-shards-keep-the-old-one) | High | A rebuilt commit set restarts its lsn, and shards keep the old one | Live | [D6](#d6-after-a-commit-set-rebuild) | 🟢 **Done** |
| [H8](#h8-an-unseen-shard-copy-that-is-ahead-is-refilled-and-its-commit-is-lost) | High | An unseen shard copy that is ahead is refilled, and its commit is lost | Live | — | 🟢 **Done** |
| [H9](#h9-a-refill-the-claim-queues-can-run-before-the-layout-hook-and-is-dropped) | High | A refill the claim queues can run before the layout hook, and is dropped | Live | — | 🟢 **Done** |
| [H10](#h10-a-snapshot-of-a-layout-set-fails-on-import) | High | A snapshot of a layout set fails on import | Live | — | 🟢 **Done** |
| [M1](#m1-the-common-point-of-a-trimmed-log-is-0) | Medium | The common point of a trimmed log is 0 | Latent (graph trim) | — | 🟢 **Done** |
| [M2](#m2-a-refused-or-failed-copy-a-new-writer-inherits-is-never-repaired) | Medium | A `refused` or `failed` copy a new writer inherits is never repaired | Live | [D7](#d7-why-a-copy-is-failed) | 🟢 **Done** |
| [M3](#m3-unseen-and-gone-are-decided-by-the-transport) | Medium | Unseen and gone are decided by the transport | Live | [D8](#d8-when-an-unseen-copy-becomes-gone) | 🟢 **Done** |
| [M4](#m4-the-step-4-limit-text-is-stale-the-code-rederives-in-process) | Low | The step 4 limit text is stale; the code rederives in process | Live | — | 🟢 **Done** |
| [M5](#m5-retention-can-delete-what-a-running-job-needs) | Medium | Retention can delete what a running job needs | Live | [D9](#d9-a-running-job-and-the-retain-limits) | 🟢 **Done** |
| [M6](#m6-the-claim-waits-for-every-rebuild) | Medium | The claim waits for every rebuild | Live | [D10](#d10-what-a-claim-waits-for) | 🟢 **Done** |
| [M7](#m7-an-unknown-error-is-a-refusal) | Medium | An unknown error is a refusal | Live | — | 🟢 **Done** |
| [M8](#m8-the-build-cap-is-per-process-and-refills-have-none) | Medium | The build cap is per process, and refills have none | Live | [D11](#d11-where-the-build-cap-lives) | 🟢 **Done** |
| [M9](#m9-readers-see-entries-that-are-later-discarded) | Medium | Readers see entries that are later discarded | Latent (step 13) | [D12](#d12-reads-of-unacked-entries) | 🟢 **Done** |
| [M10](#m10-one-bad-renew-stops-the-writer-forever) | Medium | One bad renew stops the writer forever | Live | [D16](#d16-a-failed-renew) | 🟢 **Done** |
| [M11](#m11-replay_tail-writes-to-every-answering-copy-whatever-its-state) | Medium | `replay_tail` writes to every answering copy, whatever its state | Live | — | 🟢 **Done** |
| [M12](#m12-a-shard-reference-that-dies-after-the-first-fill-pass-fails-the-claim) | Medium | A shard reference that dies after the first fill pass fails the claim | Live | — | 🟢 **Done** |
| [M13](#m13-two-rebuilds-of-one-copy-in-one-process-share-a-second-database) | Medium | Two rebuilds of one copy in one process share a second database | Live | — | 🟢 **Done** |
| [M14](#m14-a-fresh-read-past-the-cursor-passes) | Medium | A fresh read past the cursor passes | Live | — | 🟢 **Done** |
| [L1](#l1-step-9-snapshots-a-shard-copy-that-step-7-says-is-never-snapshotted) | Low | Step 9 snapshots a shard copy that step 7 says is never snapshotted | Live | [D13](#d13-a-behind-shard-copy-past-the-log) | 🟢 **Done** |
| [L2](#l2-trimmed-space-is-not-returned-and-graph-logs-grow-until-step-14) | Low | Trimmed space is not returned, and graph logs grow until step 14 | Live | [D14](#d14-log-size-before-step-14) | 🟢 **Done** |
| [L3](#l3-rows-can-differ-while-logs-match) | Low | Rows can differ while logs match | Live | [D15](#d15-row-checks-and-upgrades) | 🟢 **Done** |
| [L4](#l4-lost-can-move-a-doc-backwards) | Low | `lost` can move a doc backwards | Latent (step 13) | — | 🟢 **Done** |
| [L5](#l5-refill-holds-the-whole-item-table-in-memory) | Low | Refill holds the whole item table in memory | Live | — | 🟢 **Done** |
| [L6](#l6-the-age-limit-uses-the-writers-clock) | Low | The age limit uses the writer's clock | Live | — | 🟢 **Done** |
| [L7](#l7-a-timed-out-maintenance-read-mishandles-the-shared-socket) | Low | A timed-out maintenance read mishandles the shared socket | Latent (graph trim) | — | 🟢 **Done** |
| [L8](#l8-a-postgres-restore-stops-every-claim-until-the-fence-catches-up) | Low | A Postgres restore stops every claim until the fence catches up | Live | — | 🟢 **Done** |

## Fix order

1. **H1.** 🟢 **Done**. It is live and small: compare logs where both still have rows, keep the floor row, write a checkpoint row at a refill's alignment point, and refill a shard copy the claim finds divergent. Add a recover test that runs with `retain_log = true`.
2. **H6** with **M11.** 🟢 **Done**. A whole-shard refill holds the shard apply lock and writes queue behind it; `refill_one` reads the shard position before its fill and catches up what it missed; `replay_tail` skips `refused` and `failed` copies and never moves a copy back.
3. **H3.** 🟢 **Done**, with H2's second database: a snapshot, a `refill_one`, and the whole-shard `refill` build into a second database and switch under the lease fence.
4. **M2.** 🟢 **Done**. Repair what the claim inherits. It closes the second half of H1.
5. **M10.** 🟢 **Done**. Retry a failed renew instead of stopping. Small, and it removes a permanent outage from one transient error.
6. **M3**, **M4**, **M5**, and **H7**, before step 11 is accepted. 🟢 **Done**. Step 11 replaces the writer's 10 s `down` rule (M3) with the monitor's. **M6** and **M8** are 🟢 **done** too.
7. **H4**, **M1**, and **L7** before step 14 turns on graph trimming. 🟢 **Done**.
8. **H5** and **M9** before step 13 runs three graph copies. 🟢 **Done**.
9. The rest when the cost shows up.

Outside this order: **H8**, **H9**, and **M12** are 🟢 **done**; all three were found by layout_live tests while H3 and H6 were closed. **M7**, **M14**, **M13**, and **L8** are 🟢 **done** too (with M4, the batch of small live fixes that needed no decision).

## Decisions

Each decision names the issue it settles. A **Taken** decision shows the chosen option in bold. An **Open** decision lists its recommendation first.

| # | Question | Options | Issue | Status |
| --- | --- | --- | --- | --- |
| [D1](#d1-only-behind-on-a-trimmed-log) | How is "only behind" decided once logs are trimmed? | **Overlap plus a kept floor row and a refill checkpoint** · refill every behind copy past the log · trust the tip fence alone | H1 | 🟢 **Taken** |
| [D2](#d2-how-a-rebuild-is-fenced-and-staged) | How is a rebuild fenced and staged? | **A second database now** · fence check and building marker in place, a second database later | H2, H3 | 🟢 **Taken** |
| [D3](#d3-reads-while-a-shard-is-refilled) | What do readers get while a shard is refilled? | **A second database** · one copy at a time · empty with a `refilling` partial | H3 | 🟢 **Taken** |
| [D4](#d4-the-floor-for-_layout_commit) | What is the floor for `_layout_commit`? | **Lowest shard cursor, bounded by its own limits** · the spec as written · smaller fixed limits | H4 | 🟢 **Taken** |
| [D5](#d5-what-a-shard-cursor-names) | What does a shard cursor name? | **`(commit, fence)`** · `commit` alone | H5 | 🟢 **Taken** |
| [D6](#d6-after-a-commit-set-rebuild) | What happens to shards after a commit-set rebuild? | **New `epoch`** · a generation in the cursor and in tokens | H7 | 🟢 **Taken** |
| [D7](#d7-why-a-copy-is-failed) | How does the writer know why a copy is `failed`? | **A reason column** · a separate state | M2 | 🟢 **Taken** |
| [D8](#d8-when-an-unseen-copy-becomes-gone) | When does an unseen copy stop blocking? | **The monitor's `down`, with a 10 s writer rule until step 11** · a writer timeout only · never | M3 | 🟢 **Taken** |
| [D9](#d9-a-running-job-and-the-retain-limits) | Does a running job hold the log? | **A pin that expires** · the limits win and the job restarts | M5 | 🟢 **Taken** |
| [D10](#d10-what-a-claim-waits-for) | What must finish before a claim returns? | **`ack` copies at the head** · every copy at the head | M6 | 🟢 **Taken** |
| [D11](#d11-where-the-build-cap-lives) | Where does the build cap live? | **Postgres slots per node** · per process | M8 | 🟢 **Taken** |
| [D12](#d12-reads-of-unacked-entries) | May a reader see an unacked entry? | **Yes, documented** · an acked watermark on reads | M9 | 🟢 **Taken** |
| [D13](#d13-a-behind-shard-copy-past-the-log) | How does a behind shard copy return when the log no longer reaches it? | **Snapshot from its other copy** · refill from the commit set | L1 | 🟢 **Taken** |
| [D14](#d14-log-size-before-step-14) | How large may a log grow before step 14? | **Keep the whole graph log, with a size alert** · trim now, without point-in-time restore · build the backup anchor now | L2 | 🟢 **Taken** |
| [D15](#d15-row-checks-and-upgrades) | Are rows checked, and how is an upgrade rolled? | **Sampled digests and a written upgrade order** · refusals only | L3 | 🟢 **Taken** |
| [D16](#d16-a-failed-renew) | What does a failed renew do? | **Retry, then re-claim after expiry** · stop the writer (today) | M10 | 🟢 **Taken** |

---

## H1. A behind shard copy is `failed` at claim once its log is trimmed

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) step 5 ("a copy whose log is a prefix of the other copy's log is only behind"), [recover-5 M1](./recover-5-issues.md#m1-a-shard-is-caught-up-when-only-its-tip-fence-matches) (the whole shorter log), and [step 9](./recover.md#9-retention). Code: `Writer::prefix_of` reads `fences_through(1..=tip)` on both copies, and `same_log_prefix` needs every lsn from 1. `load_set` and `recheck_fill` call `fail_copy` on `Prefix::Divergent`. Only the write reply, the refused repair, and the unseen admit call `refill_shard`.

**Example.** Shard 1 has copies on :28731 and :28732, both at 600. :28732 stops. The writer goes on to 1100. Retention at 1000 trims :28731 through 600, the floor :28732 still holds. The writer restarts for a deploy, and :28732 is back. The claim reads :28731 at 1100 and :28732 at 600. `prefix_of` reads lsn 1..=600 on :28731, finds nothing, and returns `Divergent`. :28732 is marked `failed`. Nothing refills it, the probe skips it, and the next claim skips it again. The shard runs on one copy until an operator acts.

```mermaid
sequenceDiagram
    participant W as New writer
    participant A as :28731 (applied 1100, log 601..1100)
    participant B as :28732 (applied 600, log ..600)
    W->>A: _repl_log 1..=600
    A-->>W: no rows
    W->>B: _repl_log 1..=600
    B-->>W: rows
    Note over W: prefix check fails → Divergent
    W->>B: repl_copy = failed
    Note over B: never refilled, never probed
```

The suites miss it because every recover, layout, and Venus test config sets `retain_log = false`. The same `fail_copy` also strands a shard copy that really is divergent at claim. Step 7's Done text says such a copy waits "until step 8", and step 8 wired the refill only into the write reply.

**A refilled copy trips the same check.** `refill_one` writes rows with `run_body` and no log entries, then aligns `_repl:state` to the shard head. The copy claims applied `H` with an empty `_repl_log`. At the next claim, `prefix_of` fails in both directions: if the refilled copy is behind, its `fences_through(1..=tip)` is empty and it is `failed`; if it is the reference, its sibling reads no rows on it and the sibling is `failed`. Any step 9 refill leaves this behind: the refill passes its test, and the next takeover after a few missed writes strands the copy. The checkpoint row in fix 2 gives the comparison an anchor.

**Fix.**

1. Retention keeps the floor row: it deletes through `floor - 1`, so each copy's tip `(lsn, fence)` stays comparable on the reference.
2. A refill ends by writing one checkpoint row, `_repl_log:{l0}` with the head fence and a tag the layer ignores (for example `base`), in the same write that sets `_repl:state`. The refilled copy then provably shares history with the reference at its alignment point.
3. "Only behind" is checked over the overlap: from the higher of the two oldest rows through the behind copy's tip. Every lsn in that range matches, and the reference holds the tip row.
4. When the reference no longer holds the behind copy's tip, the copy is past the log, and a shard copy is refilled (see [D13](#d13-a-behind-shard-copy-past-the-log)).
5. A shard copy the claim finds divergent is queued for `refill_shard` after the claim returns, and is left out of the live stream until then.
6. Add a recover scenario with `retain_log = true`: stop :28732, write past one retention, restart the writer, and start :28732. The copy is caught up from :28731, and nothing is refilled. A second scenario refills a shard copy, stops it for one write, and claims: the refilled copy is caught up, not `failed`.

**Trade-offs.** Keeping the floor row costs one row per set. The checkpoint row invents history at one lsn: it is exactly the head the refill aligned to, and bodies are idempotent, so replaying over it is a no-op. Comparing only the overlap relies on the guard's `prev_fence` chain, which gives Raft's log-matching property: two copies that agree on `(lsn, fence)` agree below it. With the checkpoint row, a refilled copy keeps that chain from its alignment point forward.

**Actual:** Chosen [D1](#d1-only-behind-on-a-trimmed-log). `Mover::retain` deletes `_repl_log` through `floor - 1` and remembers the floor, so the next claim still finds that `(lsn, fence)` on the reference. A count or age limit that has passed the floor still deletes the row. `_layout_commit` stays on the inclusive point. `same_log_prefix` compares from the later of the two oldest rows through the behind copy's tip, and only when the reference still holds that tip. `refill_one` writes `_repl_log:{applied}` tagged `base` in the same statement as `_repl:state`. Catch-up does not replay that tag, and `lost` does not receive it. A shard copy the claim finds divergent is marked `failed` and refilled after the claim returns. Tests: `a_shorter_log_matches_every_fence`; recover `retention` (the floor row stays), `trimmed_shard_is_caught_up`, `refilled_shard_is_caught_up`.

### D1. Only behind on a trimmed log

Taken. Chosen: overlap plus a kept floor row and a refill checkpoint row.

- **Overlap plus a kept floor row and a refill checkpoint row (chosen).** It catches up the common case: a copy that was down while retention ran, and a copy that was refilled and then fell behind. It refills only when the logs truly disagree or no longer meet.
- **Refill every behind shard copy whose reference lacks rows.** It is simple and always safe. Every outage that crosses one retention run becomes a full refill of every shard on that node.
- **Trust the tip fence alone.** It is the cheapest, and [recover-5 M1](./recover-5-issues.md#m1-a-shard-is-caught-up-when-only-its-tip-fence-matches) already decided against it for refilled copies.

---

## H2. Snapshot and refill skip the fence

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — snapshot](../scale.md#snapshot) steps 3–4, [scale.md — refill](../scale.md#refill) steps 2–4, and step 8's ordered replay. The takeover rule says safety does not depend on renew because every copy checks the fence. Code: the snapshot in `writer.rs` runs `REMOVE DATABASE`, imports, and then `UPSERT _repl:state … fence = {writer_fence}` with no check. `refill_one` does the same, writes each pack with `run_body`, and ends with an unconditional `UPSERT _repl:state`. `replay_tail` uses `run_body` too.

**Example.** Writer P1 holds fence 7 and starts a long snapshot of :28732. P1 stalls (a GC pause, or Postgres unreachable) and its lease expires. P2 claims fence 8 and stores 8 on both copies. P1 resumes: it removes :28732's database, which deletes the stored fence 8, imports, and writes `fence = 7`. :28732 now accepts P1's next entry. Until P2 writes to :28732 again, two writers append to one copy, and a copy P2 had counted as fenced holds an entry P2 never issued.

```mermaid
sequenceDiagram
    participant P1 as P1 (fence 7, stalled)
    participant P2 as P2 (fence 8)
    participant B as :28732
    P2->>B: fence = 8
    P1->>B: REMOVE DATABASE, DEFINE, import
    P1->>B: UPSERT _repl:state fence = 7
    P1->>B: entry n+1 (writer_fence 7) → ok
    Note over B: a stale writer's entry on a fenced copy
```

`refill_one` and `replay_tail` have the same hole without a takeover in the picture: their bodies carry no fence check at all.

**Fix.**

1. Every unguarded body (refill packs, the refill tail, `replay_tail`) starts with the guard's first line, in the same transaction: `IF _repl:state.fence > $writer_fence { THROW "fenced" }`.
2. Before the destructive step, one fenced write on the target: `UPDATE _repl:state SET fence = $wf, building = true WHERE fence <= $wf`. Zero rows means another writer owns the copy, and the rebuild stops.
3. Right after `DEFINE DATABASE`, write `_repl:state` with that fence and `building = true` before the import or the first pack (see H3).
4. The final state write is `fence = math::max(fence, $wf)` and fails when the stored fence is higher.

**Trade-offs.** Steps 1, 2, and 4 are small. A window of one round trip remains between the check in step 2 and `REMOVE DATABASE`, because a database removal cannot share a transaction with a row check. Only a build into a second database closes that window: the copy switches over through a fenced update of `repl_copy` in Postgres. That needs a database-name column, router support, and twice the disk while it builds.

**Actual:** Chosen [D2](#d2-how-a-rebuild-is-fenced-and-staged). `LaneCopy::snapshot` and `refill_one` import into `{repl_set.database}__{node}` on that node (or back into the set name when the copy already serves the other one). They write `_repl:state` there, and `refill_one` writes the `base` checkpoint there. `switch_copy_database` then sets `repl_copy.database` only while `repl_lease.holder`, `fence`, and `lease_until > now()` match this writer. Zero rows drops the new database and leaves the live one. A successful switch points the lane at the new name and then removes the previous database on that node. Readers and the router follow `COALESCE(repl_copy.database, repl_set.database)`, so they stay on the old database until the switch. `replay_tail` still writes the live database, and its body starts with the guard's fence check. A half-built name is removed at the start of the next build of that copy. Tests: recover `a_lost_lease_does_not_switch_the_database`, `empty_database`, `extra_row_gone`, `refilled_shard_is_caught_up`.

**Follow-up (2026-12-02).** The second name was `{set}__{node}`, chosen from the writer's memory of the name the copy serves. A writer that lost the lease could therefore pick the name a later writer had just switched to, and its `REMOVE DATABASE` before the import deleted that live database. The lease check guards only the switch, not that removal. Now the name is `{set}__{node}__f{fence}` (with `b` when the copy serves that name already), and the current name is read from Postgres. A stale writer builds under its own, lower fence and can never collide with a later writer. Each build first removes this copy's databases from older fences other than the one it serves, so a crashed build no longer waits for a build that reuses its name. `store::switch_copy_databases` locks the lease row `FOR SHARE`, so a claim cannot commit between the lease check and the update. Test: recover `a_stale_rebuild_does_not_remove_the_new_database`, which fails with the old naming (the new holder's rows are gone).

### D2. How a rebuild is fenced and staged

Taken. Chosen: a second database now.

- **A second database now (chosen).** The live database is never removed until a Postgres switch that succeeds only while this process still holds the lease fence. A stale writer's switch fails and its new database is dropped. Readers keep the old database until the flip. Disk is doubled only while the build runs.
- **In place, with the fence check, the fenced state write, and a building marker.** It closes the long stall. The one-round-trip window between the check and `REMOVE DATABASE` stays, and readers see an empty database for the whole build.

---

## H3. A rebuild in progress looks current, or reads empty

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — snapshot](../scale.md#snapshot) (no state while it builds), [scale.md — refill](../scale.md#refill), and [scale.md — read path](../scale.md#read-path) ("reads ignore `joining`, `lagging`, `refused`, and `failed`"). Code: the snapshot imports the source's whole export, including `_repl:state` and `_repl_log`. `refill_one` leaves `repl_copy.state` as it was. `refill_trimmed` refills every live copy of the shard one after another while each stays `in_sync`.

**Example: a crash mid-import.** The export carries the source's `_repl:state`, say applied 900. If the import writes that row before the data tables (this needs checking: `_repl` sorts before lowercase table names), a crash leaves a database that claims 900 and holds part of the rows. The next claim reads 900 and treats the copy as current: a write target, a possible reference, and a catch-up source. Even a complete import that is interrupted before step 4 leaves the export's position. That position is only safe if the export is one consistent read.

**Example: reads during a refill.** Retention moves shard 0's cursor past the log while both copies are `in_sync`. `refill_trimmed` used to empty :28731, refill it, then empty :28732, while `repl_copy.state` stayed `in_sync`. H2 closed that window for snapshot and `refill_one`: the build lands in a second database, and the live one stays readable until the switch. A crash before the switch leaves the previous database in place. The whole-shard `refill` still marks every copy `in_sync` before the first pack lands on an empty database. A word search during that time reads an empty shard and reports no `partial`, because the cursor check runs only when the caller passes `min_commit`.

**Example: a crash mid-refill heals only by accident.** `refill_one` removes :28732's database and the writer process dies before the first pack. :28732 stays `in_sync` in Postgres with an empty database. The probe skips `in_sync` copies, and with no new write to that shard there is no `gap` to start a catch-up. The copy serves empty reads until the next claim (a writer restart) fills it from 0, or until step 11's sweep notices its position.

**Fix.**

1. Leave `_repl` out of the import, either with the export's table list or by dropping those statements from the dump. Write `_repl:state` with `building = true` and applied 0 right after `DEFINE DATABASE`.
2. A state read that sees `building` treats the copy as applied 0 with nothing to compare: never the reference, never a catch-up source.
3. Set the copy `joining` in Postgres before the destructive step, and `in_sync` only after its catch-up reaches the head.
4. Refill the copies of one shard one at a time, and keep another copy readable while each one is built (see D3).

**Trade-offs.** Dropping `_repl` from the dump couples the code to the export format. The export's table list is cleaner if SurrealDB v2.7 supports it. Marking the copy `joining` raises health to yellow for the whole rebuild, which is the truth. Refilling one copy at a time doubles the wall time, and readers see the old rows meanwhile. Those rows are stale, and a reader that cares passes `min_commit`.

**Actual:** Chosen [D3](#d3-reads-while-a-shard-is-refilled), the second database from [D2](#d2-how-a-rebuild-is-fenced-and-staged), which makes fixes 1–4 unnecessary. No rebuild writes the database a copy serves, so a partly imported or partly filled database is never read, compared, or used as a source:

- **Crash mid-import, crash mid-refill.** The import or the packs land in the second database. Its `_repl:state` is overwritten with `L0` (snapshot) or the shard head (refill) before the switch. A crash before the switch leaves the live database and `repl_copy.database` unchanged. The next build of that copy removes the half-built name (see the H2 follow-up).
- **Whole-shard `refill`.** It reads `L0`, the items, and the commit tail once, builds every copy's second database from them, and switches all copies in one Postgres transaction (`store::switch_copy_databases`, which locks the lease row `FOR SHARE` so a claim cannot raise the fence between the check and the update). A copy that fails to build drops every second database and leaves the live ones. Copies are no longer marked `in_sync` before the first pack: each is aligned to the shard head after the switch, with a `base` checkpoint row, as `refill_one` does. The shard's `_repl_log` is not written, so the old `reset_progress` and `revive` are gone.
- **Previous database.** Removed after the copy is aligned. A failed removal is logged and does not fail the refill.

Test: layout_live `refill_switches_every_copy_together` holds the refill after every copy is built: both copies still serve the set name, the live databases are empty, the second databases hold the rows. After the switch both copies serve `{database}__{node}__f{fence}`, and `Layout::read` returns the rows.

### D3. Reads while a shard is refilled

Taken. Chosen: a second database.

- **A second database (chosen).** The same mechanism as D2. Readers see the old rows until the flip, on every copy, and every copy of a whole-shard refill flips in one transaction.
- **One copy at a time.** Readers keep a complete, older shard. It needs no new storage, and it does not help a shard whose every copy is being refilled.
- **Empty, with `partial` reason `refilling`.** It is the cheapest. Readers see a hole in word search for the length of the refill, which on a large wiki is minutes.

---

## H4. Commit-set retention deletes the shard queue

**Severity:** High. **When:** Latent until graph commit sets are trimmed (step 14, or tests with `trim_graph`). **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [step 9](./recover.md#9-retention) ("Commit-set retention does not wait for shard cursors", and its Do not line), and [scale.md — log retention](../scale.md#log-retention). Code: `Mover::retain` deletes `_layout_commit:..={through}` with the same `through` as `_repl_log`, so the floor is the graph copies. `load_set` ends with `retain_scheduled`, and `Layout::open` claims the commit set before it attaches shards and runs `rebuild_queue`.

**Example.** Both search nodes restart for a deploy and are gone for two minutes. The writer commits 600 times. At commit 500 retention trims `_repl_log` and `_layout_commit` through 500, because the graph copy applied every commit. When the nodes return, every shard's cursor is below the oldest `_layout_commit` row, and every shard of every wiki is emptied and refilled. Step 8's ordered replay from the cursor, the cheap path, never runs. A writer restart behaves the same way: the claim's retention trims `_layout_commit` before `rebuild_queue` reads it.

The spec conflates two logs. `_repl_log` on the commit set serves graph copies, and every graph copy applies it at once. `_layout_commit` is the queue for shards, and its readers are the shard cursors.

**Fix.**

1. Give `_layout_commit` its own floor: the lowest shard cursor across the layout's shards, read from the writer's memory or from each shard's in-sync copy.
2. Bound it by the same kind of limits: past `REPL_LOG_RETAIN` entries or `REPL_LOG_RETAIN_SECS`, the row goes, and that shard is refilled. "Does not wait for shard cursors" then means "a shard down past the limits does not hold the queue".
3. Claim-time retention of a commit set runs after `rebuild_queue` has read the cursors.

**Trade-offs.** `_layout_commit` rows hold whole search bodies, so keeping them up to the limits costs disk on the graph nodes: a wiki that writes 1M commits a day holds a day of search bodies. A replay of the queue is far cheaper than a refill of every shard, and a search pool restart is a routine event.

**Actual:** Chosen [D4](#d4-the-floor-for-_layout_commit). `Mover::retain` trims `_layout_commit` with its own point, `layout_commit_through`: the lowest shard cursor, unless a count or age limit has passed it (then the row goes and that shard refills), never past what every graph copy applied, and never at or above a job's pin (M5). The layout reports the floor through its hook (`ShardFix::commit_floor`: the minimum of the cursors it knows, `None` while any shard's is unknown); `rebuild_queue` records each shard's cursor as it reads it. With no hook (the claim of the commit set, before `Layout::open` reads the cursors), the floor is unknown and only the limits trim `_layout_commit`, which settles fix 3. The writer tracks the `_layout_commit` trim point (`SetRt.commit_trimmed`) apart from `_repl_log`'s. The test found a second half of the bug: `trimmed_behind`, `oldest_commit`, and `inherited_trim` judged a shard "past the log" by the commit set's `_repl_log` trim and its oldest `_repl_log` row, so even a kept queue was refilled; they now read `_layout_commit`. Tests: layout_live `a_short_search_outage_keeps_the_queue` (the queue survives retention, the shards replay it, nothing is refilled), `a_writer_restart_during_a_search_outage_replays_the_queue` (the claim's retention keeps it too; both fail with the old trim), `a_shard_past_the_retain_limit_is_refilled` (`REPL_LOG_RETAIN` of 1: the limit wins and the shards refill, ending complete), and the `layout_commit_through` unit test.

### D4. The floor for `_layout_commit`

🟢 **Taken**. Chosen: the lowest shard cursor, bounded by its own limits.

- **The lowest shard cursor, bounded by its own limits (recommended).** A short search outage replays the queue. A long one refills.
- **The spec as written.** It is the simplest, and every search outage longer than one retention run refills every shard.
- **Smaller fixed limits for `_layout_commit`, such as 100k entries or 1 h.** It caps the disk cost on graph nodes and keeps replay for short outages.

---

## H5. Refill reads `L0`, the items, and the tail from different copies

**Severity:** High. **When:** Latent until step 13 runs more than one graph copy. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — refill](../scale.md#refill) step 1 ("on an in-sync commit-set copy, read `L0`") does not require steps 3 and 4 to read that same copy. Code: `commit_head` takes the highest `applied_lsn` across every copy whose node answers — it has no state filter, so a `refused`, `failed`, or divergent-tip copy counts. `read_item_table` and `read_commits` read the first `in_sync` copy in Postgres order. `read_commits` collects rows into a map; a row the chosen copy does not have is absent from the map, and the callers (`refill`, `refill_one`, `rebuild_queue`, `replay_tail`) iterate the map — a missing commit is skipped, and the cursor is still noted at the head.

**Example.** Three graph copies. G1 and G2 are at 1000. G3 is at 950 and still `in_sync`, because it is within `REPL_LAG_MAX` (64) of the head. A refill reads `L0 = 1000` from the highest copy, reads `_layout_item` from G3, which holds the items as of 950, and applies the tail after 1000. Commits 951..=1000 never reach the shard. Its cursor says 1000, so nothing finds the gap until each of those docs is written again.

Even with one copy for every read the gap survives. The chosen copy is `in_sync` and up to `REPL_LAG_MAX` behind the writer's live head, and the rows above its tip are absent from the map. `refill` and `refill_one` still note the cursor at the head. `rebuild_queue` queues only what it read, and the next live commit moves the cursor past the missing range.

**A second case.** `L0` is the highest applied across copies, and that can be an unacked tip: G3 committed 1001 under the old fence, and the new writer discards it and issues a different 1001. The shard's cursor is already 1001, so the new 1001 is never applied. The cursor names a commit by lsn alone.

**Fix.**

1. Choose one source copy: an in-sync commit copy at the writer's acked head (the claim's reference after a takeover). Read `L0`, `_layout_item`, and `_layout_commit` from it, with `L0` as its `applied_lsn`.
2. Read the tail through the writer's head from the same copy, waiting for it to reach that head.
3. Store `(commit, fence)` in `_layout:cursor` (see D5).

**Trade-offs.** One source carries the whole refill's read load. A cursor with a fence changes every cursor comparison: the queue, `trimmed_behind`, fresh reads, and `lag`.

**Actual:** Chosen [D5](#d5-what-a-shard-cursor-names). Fixes 1 and 2: `CommitSource` is one commit-set copy that is `in_sync`, not catching, and at the writer's head (`Writer::copies_at_head`, then its `_repl:state` gives `L0` and its fence). A refill reads `L0`, the `_layout_item` pages, and the `_layout_commit` tail from it, after `wait_through` sees it hold the head the tail runs to (at most 10 s, or the refill fails and is retried); `rebuild_queue` and `replay_tail` read through it too. `commit_head` (the highest copy, any state) is gone, and `read_commits` no longer picks "the first in-sync copy". Fix 3, scoped: `_layout:cursor` stores `fence` next to `commit` (every shard body, from the commit's fence: the writer's for live commits, the source's for `L0`, each row's for a tail or a replay), and `_layout_commit` rows store `$fence`. The comparison that matters is at `Layout::open` (`refill_stale_cursors`): a shard copy whose cursor is past the head, or names an lsn the commit set holds under another fence, applied a commit the commit set does not hold, and is refilled. The queue, `trimmed_behind`, fresh reads, and `lag` still compare lsns: a copy that returns later meets the shard log's own `(lsn, fence)` chain, which already refills a copy whose entries a new writer replaced, and read tokens stay numbers. Tests: layout_live `a_refill_reads_one_commit_copy_at_the_head` (two commit copies, the first in node order held behind: the refill ends with every row), `a_cursor_past_the_head_is_refilled`, and `a_cursor_with_another_fence_is_refilled` (which also checks a cursor names its commit's fence); each fails without its fix. Writing it also fixed `replay_body`, which read the cursor with `FROM ONLY` and failed on a copy with no cursor yet (as in [M14](#m14-a-fresh-read-past-the-cursor-passes)).

### D5. What a shard cursor names

🟢 **Taken**. Chosen: `(commit, fence)`.

- **`(commit, fence)` (recommended).** A discarded and reissued commit lsn is detected as a different commit, the way the log detects it.
- **`commit` alone.** It is simpler, and it depends on refill never reading an unacked tip. Step 1 of the fix guarantees that only while the source is chosen at the acked head.

---

## H6. A refill races the live apply of its shard

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. This is an implementation bug in step 9, plus a gap in the spec. [Back to summary](#recover-spec-review)

**Where:** [scale.md — refill](../scale.md#refill) says nothing about live applies to the same shard. Code: the live apply path (`apply_group` with `drain_queue`) takes the shard apply lock. The trimmed branch of `probe_set` calls `refill_trimmed` without it, and `refill_shard` (`ShardFix::refill_copy` → `refill_one`) runs on a writer lane — the write reply, the refused repair, and the unseen admit — which is a per-set lane, not the shard apply lock. `rebuild_queue` runs once at open, before the pump starts, so the probe and lane paths are the live hazard. `refill_one` reads the items and the tail, then reads the shard set's `head_fence` at the end and writes that as the copy's position.

**Example.** A refill of shard 0 on :28732 reads the tail through commit 700. Commit 701 arrives. The fan-out writes shard entry 41 to :28731 only, because :28732 is marked catching. `refill_one` then reads the shard head, 41, and writes `applied_lsn = 41` onto :28732. :28732 now claims entry 41 and lacks its rows. The next entry, 42, passes the guard there, and the doc from commit 701 is missing on that copy for good.

**Fix.** Every refill runs under the shard apply lock, from the moment it reads `L0` through its state write. Live applies for that shard queue behind it. The spec's Refill section states it: live applies for that shard wait while it runs.

**Trade-offs.** Live shard applies run after the commit acks, but `Layout::write` awaits `fan_out`, which takes each shard's apply lock. Holding that lock for a whole refill makes every write to the wiki wait for the refill, not only the queue for that shard. The fix needs the write to hand a locked shard to the queue (`try_lock`, as the pump does) instead of waiting. Revalidated 2026-12-02 while closing H3.

**Actual:** Two cases, because not every refill can hold the lock.

- **Whole-shard refills** (`refill`, and `refill_trimmed` from the probe, the queue drain, and `rebuild_queue`) hold the shard apply lock and mark the shard `refilling`. A write whose shard is marked queues its commit at once; one that cannot get the lock within `APPLY_WAIT` (1 s) queues it too. The pump applies the queue in order after the refill. The refill then drops only the queued commits at or below the cursor every refilled copy reached, not the whole queue as before, so a commit acked after the fill read its tail is not lost. The probe takes the lock with `try_lock` and retries on its next tick.
- **`refill_one`** cannot take the lock: the writer calls it from inside a live apply (a `divergent` reply, a refused repair, an unseen admit), which already holds it. It reads the shard position before the commit tail, so every entry at or below that position belongs to a commit the fill holds. After the switch, `Writer::align_copy` marks a copy whose position is below the current head `lagging`, not `in_sync`, and the layout starts its catch-up from the other copy's log.

Tests: layout_live `a_commit_during_a_refill_reaches_the_refilled_copy` holds the refill a claim queued before its switch, writes a commit that lands on :28731 only, and releases it: :28732 catches up that commit with no further write. It times out when `align_copy` never reports a copy behind. `refill_applies_commits_after_l0` now asserts that a write during a held whole-shard refill returns within 3 s.

---

## H7. A rebuilt commit set restarts its lsn, and shards keep the old one

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [step 8](./recover.md#8-shard-repair) ("A commit set with no copy left calls `rebuild(set)`"), [scale.md — shard cursor](../scale.md#shard-cursor), and `min_commit` / `min_lsn` on reads. Code: `rebuild` starts the set from head 0, and `reset_progress` resets a plain set's positions.

**Example.** Every graph copy is wiped. The owner's `rebuild` writes the wiki again from commit 1. Shard cursors are still at 5000. The queue is "after the cursor, up to the head", so with the head at 300 it is empty, and no rebuilt commit reaches a shard. The next live commit, 301, sets each cursor back to 301. Rows of docs deleted before the wipe stay on the shards. A caller holding `min_commit = 4000` from before the wipe reads shards whose cursor said 5000 and passes the check.

The same holds for `min_lsn` on any set whose copies were all wiped and restarted from 1.

**Fix.** After a commit-set rebuild, raise `layout_db.epoch`. New shard sets are refilled from the rebuilt `_layout_item`, and the old epoch is dropped after the flip. A token from before the rebuild carries the old epoch, and a read with it reports `behind`.

**Trade-offs.** A new epoch doubles search storage during the refill, and it is the path the spec already has for any other `shard_count` change. A generation number in the cursor and in every token avoids the second copy of the data and touches every comparison.

**Actual:** Chosen [D6](#d6-after-a-commit-set-rebuild). No code moved an epoch before; this is a small flip for this case. The writer records a claim of a commit set whose every copy it read was empty (`Writer::restarted`). `Layout::open` then moves the layout to the next epoch when the current epoch's shards hold history (a copy answers with a cursor or a position above 0), or when no shard copy answers; a new layout, whose shards answer empty, does not move. `flip_epoch` writes the new shard sets first (same pool, namespace, copies, ack, lease, and nodes; database `{name}__e{epoch}`), then moves `layout_db.epoch` with one conditional update, so a crash in between leaves the old epoch and the next open repeats it. Each open then removes earlier epochs' shard sets: every database a copy holds for the set, then the copy row, and the set row once no copy is left; a node that does not answer keeps its row for the next open. The new shards start empty, consistent with the wiped graph, and fill from the owner's rebuilt commits. Tokens stay numbers, not `(epoch, commit)`: an old token reads as `behind` because the new cursors start at 0. That holds until the new history passes the token's number, which the owner's rebuild does with a newer state anyway. Tests: layout_live `a_restarted_commit_set_moves_the_shards_to_a_new_epoch` (fails without the flip), and the `epoch_database` unit test. It found [M14](#m14-a-fresh-read-past-the-cursor-passes).

### D6. After a commit-set rebuild

Taken. Chosen: a new `epoch`.

- **A new `epoch` (recommended).** It reuses the rebuild path, and old tokens fail closed.
- **A generation in the cursor and in `min_commit` / `min_lsn`.** No second copy of the data. Every reader, the queue, and `lag` must compare generations, and the old shard rows still need a refill.

---

## H8. An unseen shard copy that is ahead is refilled, and its commit is lost

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [recover.md step 5](./recover.md#5-takeover) and [recover-5 H5](./recover-5-issues.md#h5-a-silent-shard-copy-is-left-out-and-the-next-entry-reuses-its-lsn). Code: the shard branch `Writer::admit_unseen` gained in step 8 kept the head the claim chose and refilled any unseen copy that answered above it. `rebuild_queue` starts each shard's queue after the highest cursor across its copies.

**Example.** Shard 0 has :28731 at lsn 1 (commit 1) and :28732 at lsn 2 (commit 2, acked on the commit set, shard entry on :28732 only). :28732 misses the claim's 400 ms state read and answers the cursor read: the cursor is 2, so the queue holds only commit 3. When :28732 answers again, the writer keeps head 1, sends commit 3 as lsn 2 under the new fence, and refills :28732. :28731 never receives commit 2: its rows lack that doc, its cursor says 3, and it is `in_sync`. Nothing detects it ([L3](#l3-rows-can-differ-while-logs-match)). Found by layout_live `a_silent_shard_copy_keeps_its_lsn`, whose fault (a per-socket `hold_state`) was lost on the claim's redial, so the test failed earlier and hid this.

**Actual:** An unseen shard copy that answers above the head is the reference when its `_layout:cursor` is past the head copy's: it holds the only shard entry of a commit the queue no longer covers. The head copy catches up from its `_repl_log`, and nothing is refilled. When the cursor is not past the head copy's (recover `shard_divergent` plants an entry no commit backs), the head stays and that copy is refilled, as before; the queue covers every commit the head copy lacks. A cursor that cannot be read keeps the copy unseen for that pass. `Cluster::hold_state` is now a per-node fault, so a redial gets it too. Tests: layout_live `a_silent_shard_copy_keeps_its_lsn` (now asserts :28731 holds commit 2's row), recover `shard_divergent`.

---

## H9. A refill the claim queues can run before the layout hook, and is dropped

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [H1](#h1-a-behind-shard-copy-is-failed-at-claim-once-its-log-is-trimmed) fix 5 ("a shard copy the claim finds divergent is queued for `refill_shard` after the claim returns"). Code: `Layout::open` attaches its shard sets (whose claims queue those refills in spawned tasks) before it calls `Writer::set_shard_fix`. A queued refill that ran first found no hook, and `refill_shard` without a hook only marks the copy `failed`.

**Example.** A writer restarts and finds :28732's copy of shard 0 divergent. The claim marks it `failed` and spawns its refill. The refill runs before `Layout::open` installs the hook, so the copy stays `failed`: never refilled, never probed, and every later claim skips it ([M2](#m2-a-refused-or-failed-copy-a-new-writer-inherits-is-never-repaired)). The shard runs on one copy until an operator acts. Found while writing the H6 test: the claim's refill never started, and nothing was logged.

**Actual:** Until the hook is set, `queue_shard_refills` keeps the copies in `pending_refills`, under the same lock as the hook, so each refill is either started or kept, never dropped. `set_shard_fix` starts the held refills. A writer used without a layout keeps the copy `failed`, as before. Tests: layout_live `a_commit_during_a_refill_reaches_the_refilled_copy` depends on that refill running. `a_shard_prefix_is_the_whole_shorter_log` passed only because the refill was dropped: it now holds the refill to check the copy is `failed` with its log untouched, then checks that the refill brings it back `in_sync` with every row and that the next write reaches it.

---

## H10. A snapshot of a layout set fails on import

**Severity:** High. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [scale.md — snapshot](../scale.md#snapshot) step 3. Code: `http::import` failed on any statement in the response with `"status":"ERR"`. Found by the L1 test.

**Example.** Both layout tables declare `rids` as `TYPE array<string>`: `_layout_item` on every commit set, `_layout_rids` on every shard. SurrealDB declares `rids[*]` with it, and its export declares `rids[*]` again. Importing that export into the empty second database fails on "The field 'rids[*]' already exists", so the whole snapshot fails. Every snapshot of a commit-set copy or a shard copy failed: a divergent or refused graph copy (step 7, M2), a copy behind the log (step 9, L1), a copy the claim rebuilds in the background (M6). The recover suite's commit sets do not create the layout tables, so it did not see this.

**Actual:** `http::import_failed` parses the response and ignores exactly one error, a field `…[*]` that already exists, which is SurrealDB's own re-declared element field; any other error still fails the import, and a response that is not the usual JSON list fails on any `ERR`. Tests: the `an_import_fails_on_any_error_but_an_implied_element_field` unit test, and layout_live `a_behind_shard_copy_past_the_log_is_snapshotted`, which failed with this error before the fix.

---

## M1. The common point of a trimmed log is 0

**Severity:** Medium. **When:** Latent until graph commit sets are trimmed. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [divergence.md — detect](./divergence.md#2-detect) and [commit lost](./divergence.md#4-commit-lost), and [step 7](./recover.md#7-divergence) ("the highest `lsn` where the copy and the reference agree"). Code: `common_point` walks from lsn 1 and stops at the first lsn either log lacks.

**Example.** A commit set is trimmed through 800 on both copies. One copy holds an extra tail at 1001 under the old fence. `common_point` returns 0, and every tag on that copy from 801 to 1001 goes to `lost`. The owner re-runs 200 jobs the reference already holds.

**Fix.** Walk down from the lower tip and stop at the highest lsn in the overlap where the fences agree. With H1's kept floor row, the overlap always holds the floor. When the logs share no row, the copy is past the log and is snapshotted, and `lost` receives only the tags above the reference's tip.

**Trade-offs.** None beyond H1's floor row.

**Actual:** `common_point` walks down from the shorter tip and returns the highest lsn both logs hold under the same fence. Logs that share rows but agree on none part just below the lowest shared lsn (so untrimmed logs that differ at lsn 1 still give 0). Logs that share no row give `None`: the claim's `tail_of` then calls neither tail extra (the behind copy is caught up, or snapshotted past the log), and `common_against`, for a `divergent` reply, takes the reference's tip, so `lost` receives only what the copy holds above it. Tests: recover `the_common_point_of_a_trimmed_log` (both logs trimmed through 5, :28732's entry 8 under another fence: the common point is 7 and `lost` receives only that tag; under the old walk it received `["t", "t", "kept"]`), and the `common_point` unit test.

---

## M2. A `refused` or `failed` copy a new writer inherits is never repaired

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — refused body](../scale.md#refused-body) ("the writer repairs it") is triggered by the write that was refused. The takeover rules are silent. Code: `repair` is called only from the three write paths that hold the refused entry. `load_set`, `recheck_fill`, and `probe_set` skip `refused` and `failed`.

**Example.** :28732 refuses a body. The writer starts the repair, and the process restarts mid-snapshot. The new writer reads `repl_copy.state = refused` for :28732 and skips it in the fill and in the probe. Nothing sends it the refused entry again, so it stays `refused` on every later claim. H1's claim-time `failed` copies end the same way.

**Fix.**

1. After the claim, each copy Postgres lists `refused` is repaired from the reference's entry at that copy's `applied_lsn + 1`, through the same ladder (version, schema, data).
2. A shard copy marked `failed` for divergence is refilled.
3. A copy that is `failed` for a version mismatch, or for refusing again after a rebuild, stays `failed`. The monitor and placement own it (step 11).

**Trade-offs.** The writer must know why a copy is `failed`, and today the state does not say.

**Actual:** Chosen [D7](#d7-why-a-copy-is-failed). `repl_copy.reason` is `divergent`, `version`, or `refused_again`, checked by a constraint; `store::fail_copy` sets it with the state, and `set_copy_state` clears it when a copy leaves `failed`. Every place that fails a copy names its reason: the claim's divergent and abandoned tips, a `divergent` reply, and a refill without a layout are `divergent`; the ladder's version step is `version`; a refusal after the rebuild is `refused_again`. After the fill, `load_set` repairs what the previous writer left, without holding the claim:

- **`refused`.** `Mover::repair_refused` reads the copy's `_repl:state`, takes the entry at `applied_lsn + 1` from an in-sync copy at the head, and runs the ladder with it. A repair resend now carries this writer's fence (`Job::Entry.writer_fence`), as catch-up does: the entry was issued under the previous fence, and the rebuilt copy already stores the new one. A copy already at the head (its entry was rolled back) is caught up. A log that no longer holds the entry goes straight to the data step.
- **`failed` as `divergent`.** A shard copy is refilled; any other copy is snapshotted.
- **`version`, `refused_again`, or no reason** (a row from before the column). Left `failed`.

Shard repairs wait for the layout's refill hook, as in [H9](#h9-a-refill-the-claim-queues-can-run-before-the-layout-hook-and-is-dropped). A `Fenced` reply to a repair resend is no longer read as a second refusal. Tests: recover `an_inherited_refused_copy_is_repaired`, `an_inherited_divergent_copy_is_rebuilt`, `an_inherited_version_failure_is_left`, `version_mismatch` (reason `version`); layout_live `an_inherited_divergent_shard_copy_is_refilled`, `a_shard_prefix_is_the_whole_shorter_log` (reason `divergent`).

### D7. Why a copy is failed

Taken. Chosen: a reason column.

- **A `reason` column on `repl_copy` (recommended):** `divergent`, `version`, or `refused_again`. One state for readers, and the writer knows what to do.
- **A separate state for a repairable copy, such as `divergent`.** Readers and placement learn one more state.

---

## M3. Unseen and gone are decided by the transport

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [recover-5 H5](./recover-5-issues.md#h5-a-silent-shard-copy-is-left-out-and-the-next-entry-reuses-its-lsn) and [M3](./recover-5-issues.md#m3-the-claim-can-wait-forever-on-a-node-postgres-already-calls-down). Code: in `fence_read_set` a copy that times out is unseen, and the next shard lsn waits for it. A copy that refuses the connection twice (about 800 ms) is gone and is left out.

**Example: a partition.** A network partition drops packets between the writer and :28732 and does not reset them. Every dial times out, so :28732 stays unseen, and new shard entries wait until the partition heals, which can take hours. Word search lags the whole time on a cluster that still has a healthy copy of every shard.

**Example: a restart.** :28732's container restarts during a claim and refuses connections for two seconds. It is gone after 800 ms. On a set with `ack` 1 that is not a shard, an acked entry that only :28732 held is lost. Shards survive this, because the commit set holds the item.

**Example: a set with no answer.** Every copy of one shard is unreachable. A copy is counted unreachable only once another copy has answered, so with zero answers the claim's need stays at every copy and the loop waits for that set forever. A set's writes waiting is by design; here it is the claim that waits, so `Layout::open` for that wiki never returns while its whole search pool is down.

**Fix.** Tie both to the monitor's node state ([scale.md — failure detection](../scale.md#failure-detection)). An unseen copy stops blocking when its node is `down` (`REPL_DOWN_MS`, 10 s without a good probe). It becomes a lagging copy that is checked for divergence when it returns. A copy is left out of an `ack`-1 read set only when its node is `down`, whatever error the dial returned. Until step 11 adds the monitor, the writer applies the same 10 s rule itself. A claim whose copies are all `down` opens the layout anyway and lets each write wait on its own set.

**Trade-offs.** A shard copy that held an acked tip and is treated as gone after 10 s comes back divergent and is refilled. That is safe and costs a refill. A plain `ack`-1 set waits up to 10 s for a restarting node instead of 800 ms.

**Actual:** Chosen [D8](#d8-when-an-unseen-copy-becomes-gone), with `REPL_DOWN_MS` (`config.down`, 10 s) as the writer's rule until step 11. In `fence_read_set` a refused connection is a miss like a timeout: the claim leaves no copy out on a dial error. A copy that does not answer is unseen on every `ack` 1 set, not only on shards, so the next lsn waits for a copy that may hold the only acked tip. A claim that no copy answers within `down` returns with every copy unseen. `admit_unseen` drops a copy that has stayed silent for `down` since the claim (`SetRt.unseen_since`) while another copy of the set is a target: it is `lagging`, logged, and checked for divergence when it returns; with no other target the head is unknown and writes keep waiting. `rebuild_queue` no longer fails `Layout::open` when a shard's replay reaches no copy: the queue keeps the commits for the pump. Tests (with `down` of 1 s): recover `a_claim_no_copy_answers_opens_after_down`, `an_unseen_copy_stops_blocking_after_down` (both fail on the previous writer), layout_live `open_while_the_search_pool_is_down`.

### D8. When an unseen copy becomes gone

Taken. Chosen: the monitor's `down`, with the same 10 s rule in the writer until step 11.

- **The monitor's `down`, with a 10 s writer rule until step 11 (recommended).** One definition of "down" for writers, routers, and placement.
- **A writer timeout only.** It needs no step 11, and it can disagree with what routers see.
- **Never (today).** Correct, and a partition stops word-search updates for its whole length.

---

## M4. The step 4 limit text is stale; the code rederives in process

**Severity:** Low. **When:** Live. **Status:** 🟢 **Done**. Corrected 2026-12-02: the in-process rederive exists; the earlier version of this issue said it did not. [Back to summary](#recover-spec-review)

**Where:** [step 4](./recover.md#4-hole), Limit: under an issued successor, when the outcome is unknown, "the successors give up, and the head is re-derived from the copies at the next takeover". The code does better than the text: the transport-miss path with a newer lsn issued calls `rederive_head`, which reads `_repl:state` from every reachable copy, resets the head to the highest `(applied_lsn, applied_fence)`, marks the copies at that head `in_sync`, and starts catch-up for the rest — the claim's rule, in process. No takeover is needed.

**Example that still bites.** Lsn 40 times out on both copies, 41 is already issued, and 41 gives up. `rederive_head` runs while both copies are still unreachable: `reached` is empty, it returns without changing anything, and nothing runs it again when a copy returns. The head in memory stays 41 with a gap at 40 that no copy holds and no `_repl_log` row can fill. A copy that returns answers `gap` to the next entry; catch-up has no entry 40 anywhere, so the copy loops and the set stays wedged until a takeover.

**Fix.**

1. Update step 4's Limit text to describe `rederive_head`.
2. When `rederive_head` reaches no copy, mark the set and re-run it from the probe when a copy of that set answers again.

**Trade-offs.** One re-read of every copy of the set, and a probe branch per marked set. The wedge needs a transport miss, an issued successor, and every copy unreachable during the rederive, which is why it is Low.

**Actual:** Step 4's Limit now describes `rederive_head`. A rederive that reaches no copy sets `SetRt.rederive` and keeps the head; the next `Writer::write`, `on_gap`, or explicit `catch_up` of that set runs it again first, instead of a probe branch (a set nobody uses is not wedged for anyone). A rederive that reaches a copy clears the mark. Test: recover `a_rederive_that_reached_no_copy_runs_again` (the overlapping drop of `overlapping_drop_connection_does_not_kill_the_set`, with every state read held, so the rederive reaches nothing; once the copies answer, the first write takes lsn 4). It fails with the retry disabled.

---

## M5. Retention can delete what a running job needs

**Severity:** Medium. Rate-dependent. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [step 9](./recover.md#9-retention) and [scale.md — log retention](../scale.md#log-retention). The count and age limits trim entries reachable copies have not applied. Nothing protects a catch-up or snapshot in progress. Code: `Mover::retain` reads the floor, the limits, and `trimmed` only.

**Example.** `REPL_LOG_RETAIN` is small, or a set writes fast. :28732 starts a snapshot at `L0 = 10_000`. The export and import take longer than the limit's window. Retention (every 500 writes) trims past 10_000. Catch-up from `L0` fails with "even after a snapshot", and the next snapshot hits the same window. The copy never returns.

The age limit has the same effect on a copy that was down for just under 24 h: its catch-up runs while the entries it is about to read age out.

**Fix.** A running catch-up or snapshot pins its start lsn. Retention does not cut below a live pin. A pin expires with its job, and after a fixed time (for example twice `REPL_LOG_RETAIN_SECS`), so a stuck job does not hold the log forever. Once graph commit sets are trimmed, the pin also covers `_layout_commit`: a refill or queue rebuild reading its tail must not have that range deleted underneath it.

**Trade-offs.** A pin makes the limits soft: the log can exceed `REPL_LOG_RETAIN` while a large copy is built. That is the same trade PostgreSQL makes with replication slots, and it adds a size alert.

**Actual:** Chosen [D9](#d9-a-running-job-and-the-retain-limits). `Mover::pin(set, from)` returns a `LogPin`; retention (`Mover::retain`) clamps both the `_repl_log` and the `_layout_commit` deletes to one below the lowest live pin (`pinned_limit`) and logs when a pin holds it back. A catch-up pins from its copy's next entry, or just past what is already deleted, until `finish`; a rebuild pins from its source's position; a layout refill pins the commit set from `L0 + 1`, and a replay from the cursor's next commit. A pin older than twice `REPL_LOG_RETAIN_SECS` (at least ten minutes) is ignored. Tests: recover `retention_waits_for_a_running_rebuild` (a held snapshot keeps the entries after `L0` while retention runs with `REPL_LOG_RETAIN` of 5, and retention trims once it has finished); the `pinned_limit` unit test.

### D9. A running job and the retain limits

🟢 **Taken**. Chosen: a pin that expires.

- **A pin that expires (recommended).** A rebuild always finishes on a busy set, at the cost of a temporarily larger log.
- **The limits win.** The log stays bounded, and a large copy on a fast set may never return.

---

## M6. The claim waits for every rebuild

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [recover-5 M4](./recover-5-issues.md#m4-the-fill-is-not-rechecked-before-the-claim-returns) and [divergence.md — plain rebuild](./divergence.md#3-plain-rebuild). Code: `load_set` calls `self.mover.rebuild` for each divergent copy of a set that is not a shard before it returns, and `recheck_fill` waits until every copy is at the head.

**Example.** A graph set with one divergent copy of 5 GB. The new writer snapshots it inside the claim, and the wiki takes no writes for the whole export and import.

The only step that must finish before a new lsn is the reference's tip reaching the copies `ack` needs ([scale.md — writer takeover](../scale.md#writer-takeover) step 4).

**Fix.** The claim returns once `ack` copies hold the head. A divergent or behind copy leaves the live stream (`lagging` or `joining`), and its rebuild or catch-up runs on its lane in the background. When the copies left cannot meet `ack`, writes wait, as they do today.

**Trade-offs.** Health is yellow during the background rebuild. M4 in recover-5 exists because a fill once returned with a copy behind and nobody finished it. The background job needs an owner that retries (the probe), so that case does not return.

**Actual:** Chosen [D10](#d10-what-a-claim-waits-for), on sets that are not shards. The claim's divergent copies are snapshotted off the claim (the M2 repair queue). In both fill passes, once `ack` copies hold the head, each other copy behind it goes to `Mover::fill_in_background`, which retries its catch-up with a backoff (1 s to 30 s) until it is at the head, `refused` or `failed`, or the writer stops: the retrying owner recover-5 M4 asks for. A shard keeps its fills in the claim: its divergent copies were already refilled after the claim (H1), and the tip-abandon rule (N1, M12) depends on the fill reaching the reference. Test: recover `a_claim_does_not_wait_for_a_rebuild` (a copy that needs a snapshot, held at `L0`; the claim returns, a write lands, and the copy comes back).

### D10. What a claim waits for

🟢 **Taken**. Chosen: `ack` copies at the head.

- **`ack` copies at the head (recommended).** Write downtime after a takeover is bounded by the tip propagation.
- **Every copy at the head (today).** Simpler to reason about, and write downtime grows with the largest copy.

---

## M7. An unknown error is a refusal

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — refused body](../scale.md#refused-body) ("an error that is neither a guard reply, a transport error, nor a resource error"). Code: `SendError::from` maps any query error that does not match `resource_message` to `SendError::Body`, and `classify` makes that `Refused`.

**Example.** A copy answers a transaction conflict ("read or write conflict"), a cancelled transaction, or a server shutting down. None is on the resource list, so the copy is `refused`, then snapshotted. If the same transient error repeats on the resend after the rebuild, the copy is `failed` for good. During a rolling upgrade the version check fails it at once, with no rebuild (see L3).

**Fix.**

1. A copy is `refused` only after the same entry fails the same way twice, with one resend in between.
2. Add the known transient messages (conflict, cancelled, shutting down, not ready, timed out) to the retry class next to the resource errors.

**Trade-offs.** One extra round trip before a real refusal is handled. The message list follows SurrealDB versions and needs a test per version.

**Actual:** Both fixes. `link::transient_message` puts "can be retried", "read or write conflict", "transaction conflict", "cancelled"/"canceled", "shutting down", "not ready", "timed out", and "exceeded the timeout" in the resend class with the resource errors. `Mover::on_body_error` replaces the three places that turned one body error into `refused` (the write path, a late reply, the resend loop): it resends the same entry once, and only a second body error marks the copy `refused` and runs the ladder. A resend that applies leaves the copy in the live stream; `gap` starts its catch-up; anything else leaves it `lagging`. The tests' refusal fault is now `Fault::RejectEntry` (and `RejectEntrySlow`): it rejects that lsn on every send, including a catch-up replay, until a rebuild switches the copy, as a real refusal does; `RejectBodyOnce` is a one-off error. Tests: recover `a_one_off_body_error_is_not_a_refusal`, and the link unit test `a_transient_engine_error_is_resent_not_refused`. `schema_drift` and `schema_already_matches` count the confirming resend. `finish_does_not_revive_a_refused_copy` now accepts either result from the queued catch-up, because a real refusal refuses its replay too; it still checks that `finish` leaves the copy `refused`.

---

## M8. The build cap is per process, and refills have none

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — snapshot](../scale.md#snapshot) ("at most `REPL_MAX_BUILDS_PER_NODE` (2) snapshots run into one node at once"), and [step 2](./recover.md#2-snapshot) Done (shared by every set the process writes). Refill has no cap in the spec or the code.

**Example.** A search node is down for a day. Every wiki's writer process starts up to two snapshots into it when it returns, and with 50 processes that is 100 imports into one node. H4 makes it worse: every shard of every wiki refills at once after a search pool restart.

**Fix.** Slots in Postgres: a `repl_build` row per running build `(node_id, holder, expires)`, at most `REPL_MAX_BUILDS_PER_NODE` rows per node, renewed with the writer lease. Refills take a slot too.

**Trade-offs.** One Postgres write per build start and per renew. A crashed holder's slot lasts until it expires, so the cap can idle for one lease period.

**Actual:** Chosen [D11](#d11-where-the-build-cap-lives). `repl_build (node_id, slot, holder, token, expires)`: `Cluster::build_slot` takes the process permit and then a row, with one conditional upsert per slot number that wins only a free or expired slot, polling while all are held. A task renews the row every third of the lease, and dropping the slot deletes it. A Postgres error lets the build run on the process cap alone, logged. `refill_one` and the whole-shard refill take a slot per copy they fill. Every build takes its copy's lock before its slot and never waits for a lock while holding one, so slot holders always finish: the snapshot now takes its copy lock first, and a refill gives its slot back before it locks the next copy. Test: recover `the_build_cap_holds_across_processes` (two clusters with a cap of 1 snapshot into :28732; the second starts only after the first ends).

### D11. Where the build cap lives

🟢 **Taken**. Chosen: Postgres slots per node.

- **Postgres slots per node, shared by snapshots and refills (recommended).** The cap means what the spec says.
- **Per process (today).** No Postgres traffic, and the cap does not bound the load on a node.

---

## M9. Readers see entries that are later discarded

**Severity:** Medium. **When:** Latent until step 13 runs `ack` 2 graph sets. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — read path](../scale.md#read-path) (any `in_sync` copy) and [scale.md — divergence](../scale.md#divergence) (an unacked tip stays on its copy). No acked watermark exists.

**Example.** Three graph copies, `ack` 2. The writer commits job J on G3 only and dies. Until the next takeover, routers read G3, an `in_sync` copy, and a pack sees J's edges. The takeover discards J, and the next read no longer has them. `lost` re-runs J later.

**Fix.** Either document it, or publish the acked head: the writer sends `acked_lsn` with each entry, and a read with `min_lsn` checks `applied_lsn <= acked_lsn` as well.

**Trade-offs.** A watermark does not stop a plain read from seeing J, because SurrealDB cannot read as of an lsn. It helps only reads that already pass `min_lsn`.

**Actual:** Chosen [D12](#d12-reads-of-unacked-entries): no code change. scale.md's read path (item 6) states the contract: during a writer failure a read can see an entry no ack covered; the next claim discards it with the copy's rebuild and reports its tag to `lost`, and the owner re-runs the job. Test: recover `extra_row_gone` now also pins the read side: before the claim, :28732 is `in_sync` and serves the unacked row; after it, the row is on neither copy.

### D12. Reads of unacked entries

🟢 **Taken**. Chosen: allowed, and documented.

- **Allowed, and documented (recommended).** Graph reads during a writer failure can see a job that is later re-run. Packs already tolerate a re-run.
- **An acked watermark on reads.** A partial guard, at the cost of one field per entry.

---

## M10. One bad renew stops the writer forever

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover) assumes the holder renews until it loses the lease. Code: `spawn_renew` treats every outcome that is not a successful renew as a loss. `Ok(None)` is a real loss (another holder claimed), and `Err` is any Postgres error — a restart, a failover, one dropped connection. Both set `stopped` and end the renew loop. From then on every write bails "writer stopped".

**Example.** Postgres restarts for a config change. One renew call errors. The writer stops for good: writes to every set of that wiki fail, and nothing in `serve` watches `is_stopped` or re-claims (only tests read it). The lease expires in Postgres, so another process can take over — but in the one-process deployment this wiki has no writer until someone restarts the process. The process is healthy otherwise, so no supervisor restarts it.

**Fix.**

1. A renew error is retried with backoff, inside the lease TTL. Only `Ok(None)`, or an unbroken run of errors past the TTL, stops the writer.
2. A writer that stopped because its renews failed re-claims the lease once (a new fence) instead of staying dead; a writer that stopped on `Ok(None)` stays dead, because another holder owns the lease.

**Trade-offs.** Retrying renews keeps a writer alive through a Postgres failover, which is exactly when the fence mechanism must keep working — and it does: a duplicate holder would still be fenced by the copies. The re-claim path means one process can raise the fence twice, which the guard already tolerates.

**Actual:** Chosen [D16](#d16-a-failed-renew). `spawn_renew` retries a renew that errors, with a backoff from 250 ms up to the renew interval, and logs the start and the end of a run of errors. Writes check `lease_until` and are refused (`lease expired`) while the lease is past it, so the writer does not stop. The re-claim is the same statement as a renew: when nobody held the lease in between, it comes back with this writer's own fence, every copy still holds that fence, and the writer resumes without raising it. Fix 2's "new fence" is not needed for that case. The writer stops in two cases: the renew finds another holder (`Ok(None)`), or it comes back with a newer fence, because another holder had the lease in between and may have written; then `store::release_lease` gives the lease back at once, so the next claim does not wait out a lease this process will not use. `Writer::renew` follows the same rule. Tests: recover `a_failed_renew_is_retried` (renews fail past a 2 s lease; writes are refused, the writer is not stopped, and the next write takes the next lsn under the same fence; it fails with `writer stopped` under the old behaviour), `a_renew_after_another_holder_stops_and_releases`.

### D16. A failed renew

Taken. Chosen: retry, then re-claim after expiry.

- **Retry inside the TTL, re-claim after expiry (recommended).** A transient Postgres error costs seconds of retries, not a wiki.
- **Stop the writer (today).** One error is indistinguishable from a lease loss, and the wiki waits for a process restart or for another process to notice.

---

## M11. `replay_tail` writes to every answering copy, whatever its state

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [step 8](./recover.md#8-shard-repair) ("it applies `_layout_commit` after that copy's `_layout:cursor`"). Code: `replay_tail` runs `run_body` against every copy of the shard that answers, with no state filter and no fence check. A `refused` copy, a `failed` copy waiting for its refill, a divergent-tip holder, and a copy mid-snapshot all take the rows. Their `_repl:state` is not touched, so the data moves while the log position stays.

**Example.** The claim marks :28732's shard copy `failed` (H1) and queues its refill. The catch-up lane for that shard fires `replay_after_cursor`, and :28732 answers, so `replay_tail` writes commits 700..=710 onto it. The queued refill then removes the database — or, if the refill ran first, the replay writes rows for commits the refilled copy already has, which is harmless, or for a half-imported database, which is not. Either way :28732's rows and its `_repl:state` now disagree, and nothing detects it (L3).

**Fix.**

1. `replay_tail` targets only copies that are `in_sync` or `lagging` and not `catching` — the copies that may take rows today. `refused`, `failed`, and mid-build copies are owned by their repair.
2. The body carries the same fence line as H2's fix, so a stale writer's replay fails on a copy the new writer fenced.
3. `replay_tail` runs under the shard apply lock, as H6's fix says for every refill.

**Trade-offs.** Filtering by state can leave one commit unapplied on a copy that was moments from becoming readable; the next drain or catch-up covers it. The comment in the code says a catch-up lane cannot queue a guarded write back onto itself, which is why the body is unguarded; a state filter and the fence line keep that property and close the hole.

**Partly done (2026-12-02).** Found by the intermittent layout_live failure of `refill_applies_commits_after_l0`. `replay_tail` read the start cursor (the highest across copies) while a whole-shard refill had the live databases empty, so it was 0, and loaded the copy list after the refill switched. It then replayed commit 1 onto the refilled databases, moving a copy's cursor from 2 back to 1 and a row back to its older version. Commit 2's replay repaired it only when it reached every copy. Step 8 says the tail is applied after *that copy's* cursor; the code used one cursor for all copies. Now each replayed body checks the target copy's own `_layout:cursor` in the same transaction, after the fence line, and a copy that already holds the commit answers `past-cursor`, counted as taken. A replay can no longer move a copy backwards.

**Actual (rest):** Fix 1, changed: `replay_tail` skips a copy that is `refused` or `failed`, in Postgres or in the writer's memory; its repair owns its rows. It does not skip `catching` copies: the replay runs from a catch-up job whose source is gone, and that job's own copy is `catching` at the time. A copy that is being rebuilt gets its build in a second database, so a replay onto its live database cannot reach the result. Fix 3, replaced: `replay_tail` does not take the shard apply lock, because a live apply holding that lock can wait on the catch-up job that runs the replay. The per-copy cursor check in the same transaction does the lock's job: a replayed commit lands only on a copy whose cursor is below it, so a concurrent live apply or refill is never undone. Test: layout_live `replay_skips_a_failed_copy` (both copies miss a commit, :28732 is `failed` at reopen, and only :28731 takes the replay); it fails without the filter.

---

## M12. A shard reference that dies after the first fill pass fails the claim

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [recover.md step 5](./recover.md#5-takeover), Done, Fill: "Only a reference that stopped answering moves the head to the highest remaining copy". Code: the first fill pass in `load_set` falls back when the reference stops answering (`Prefix::ReferenceGone`, or a failed catch-up with `answers` false). `recheck_fill` does not: its `prefix_of` against the same reference returns `ReferenceGone`, and it bails `unseen copy`.

**Example.** A lagging-ahead shard reference :28732. The first pass fails to fill :28731 for a reason on :28731's side; :28732 still answers, so the claim keeps its tip and leaves :28731 `lagging` (N1). :28732 then dies before `recheck_fill`. The recheck's source is :28732, the prefix read fails, and the claim returns `unseen copy`. `Layout::open` fails until the claim is tried again, when :28732 is gone and :28731 is the reference. Seen once in about seven full layout_live runs as `a_gone_reference_abandons_the_tip` failing with `claim: unseen copy`: the test's slow-once fault on :28731 fired before it killed :28732.

**Fix.** On a shard, `ReferenceGone` in `recheck_fill` takes the same fallback as the first pass: abandon the chosen tip (`restore_abandoned`), move the head to the highest remaining copy, promote the copies at it, and recheck once more from there.

**Trade-offs.** None beyond the code: the fallback already exists for the first pass.

**Actual:** The first pass's fallback is `Writer::abandon_reference`: the head moves to the highest copy left that is not `refused` or `failed` (in Postgres or in memory), `restore_abandoned` marks a copy above it `failed` and a dead copy tied with it `lagging`, and the copies at it are promoted. On a shard, `recheck_fill` returns the source that stopped answering (a `ReferenceGone` prefix check, or a failed catch-up or a copy still behind while the source does not answer) instead of failing. `load_set` abandons it and rechecks from the copies left, at most once per read-set copy, then fails `unseen copy`. Test: layout_live `a_reference_gone_before_the_recheck_abandons_the_tip` stops the claim before the recheck (`Cluster::hold_recheck`), kills the reference, and releases it: the claim returns, :28732 is `failed`, and the next write is :28731's next lsn. It fails with `unseen copy n28732` without the fallback.

---

## M13. Two rebuilds of one copy in one process share a second database

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** The H2 follow-up named a rebuild's second database `{set}__{node}__f{fence}` (or with `b`). Two rebuilds of the same copy by one writer use the same fence. Code: a catch-up snapshot of a shard copy ([L1](#l1-step-9-snapshots-a-shard-copy-that-step-7-says-is-never-snapshotted)) runs on the copy's lane, and a `refill_one` of the same copy runs from the layout. Nothing kept them apart except `catching`, which the refill paths do not all set.

**Example.** A shard copy behind the log is snapshotted from its other copy, and a `divergent` reply starts its refill. Both read the same current name and pick the same second database. The refill's `REMOVE DATABASE` deletes the snapshot's import halfway, and the snapshot's switch then points the copy at a database the refill is still filling.

**Actual:** `Cluster::copy_build(set, node)` is a lock per copy. `LaneCopy::snapshot` and `Inner::build_copy` hold it from reading the name the copy serves (from Postgres, under the lock, since another rebuild may have switched it) through the switch and the removal of the previous database. A whole-shard refill holds its copies' locks in node order. The second rebuild of a copy waits, then builds under the other name. Test: layout_live `two_rebuilds_of_one_copy_take_turns` starts two refills of :28732 at once, holds the first before its switch, and checks that at most one build of the copy ran at a time, that the second took the other name, and that only the live database remains. It fails without the lock.

---

## M14. A fresh read past the cursor passes

**Severity:** Medium. **When:** Live. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [scale.md — read path](../scale.md#read-path) (a fresh read starts with `if _layout:cursor.commit < $min_commit THROW "behind"`). Code: `Layout::read_shard` ran that script with `link::query_json`, which skips a statement that fails and returns the next result, so the `behind` throw was swallowed and the query's rows came back. Both it and the router's `guarded` read the cursor with `SELECT … FROM ONLY _layout:cursor`, which errors on a shard that has no cursor record, before the throw; the router (which surfaces errors) then still returned the rows. A read reported `behind` only when no in-sync copy existed.

**Example.** A caller writes commit 40 and reads with `min_commit = 40` while a shard copy has applied only 39. The copy is `in_sync`, it answers, and the read returns its rows without commit 40 and without `partial`. After an epoch flip (H7), a token from before passes on the new, empty shards.

**Actual:** `read_shard` uses `query_json_last`, which surfaces the throw. Both scripts read `(SELECT VALUE … FROM _layout:cursor)[0] ?? 0` and `(SELECT VALUE applied_lsn FROM _repl:state)[0] ?? 0`, which is 0 when the record does not exist. Test: layout_live `a_fresh_read_past_the_cursor_is_behind` (`Layout::read` and `Router::read_set` both answer `behind` past the cursor and return rows at it); it fails on the previous `read_shard`.

---

## L1. Step 9 snapshots a shard copy that step 7 says is never snapshotted

**Severity:** Low. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [step 9](./recover.md#9-retention) ("a copy behind the oldest remaining entry returns by snapshot") against [step 7](./recover.md#7-divergence) Done ("a shard copy is not snapshotted") and [scale.md — divergence](../scale.md#divergence). Code: a behind shard copy whose catch-up finds the log trimmed is snapshotted from its other copy, and the catch-up's snapshot fallback has no shard check.

**Fix.** State the rule by cause. A divergent shard copy is refilled from the commit set. A shard copy that is only behind and past the log is snapshotted from its other copy, which holds valid history for it.

**Actual:** Chosen [D13](#d13-a-behind-shard-copy-past-the-log). The code already took that path; scale.md (divergence) and recover.md (steps 7 and 9) now state the rule by cause. Its first test found that the path had never worked: [H10](#h10-a-snapshot-of-a-layout-set-fails-on-import). Test: layout_live `a_behind_shard_copy_past_the_log_is_snapshotted` (`REPL_LOG_RETAIN` of 2 trims :28731's shard log past :28732; catch-up snapshots it from :28731, one snapshot and no refill, and both copies end with the same rows).

### D13. A behind shard copy past the log

🟢 **Taken**. Chosen: a snapshot from its other copy.

- **A snapshot from its other copy (recommended).** One export and import, and the other copy's rows are the same projection.
- **A refill from the commit set.** One rule for every shard repair, at the cost of a full item-table read per copy.

---

## L2. Trimmed space is not returned, and graph logs grow until step 14

**Severity:** Low. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [step 6](./recover.md#6-journal-storage) Measured (a range delete returns no disk space) and [step 9](./recover.md#9-retention) (`venus-graph serve` does not trim graph commit sets). No spec covers compaction, and no limit applies to graph logs before step 14.

**Fix.** Compact the `_repl_log` key range after a large trim if SurrealDB exposes it, or rely on RocksDB's background compaction and measure it. Until step 14, set a hard size alert per graph log, and state the expected growth (commits per day × average body) in the plan.

**Actual (L2):** Chosen [D14](#d14-log-size-before-step-14). Graph logs stay whole (`trim_graph` off in serve). `Mover::alert_log_size` runs at the start of every retention run, from memory (head minus trimmed): past `REPL_LOG_ALERT` (5M, `0` off) it logs one `ALERT`, and again only after the log drops back under it. scale.md (log retention) states the expected growth, why the graph log is kept, the floor step 14's backups will give, and that disk comes back only through RocksDB compaction. Test: recover `the_log_size_alert`.

### D14. Log size before step 14

🟢 **Taken**. Chosen: keep every graph log entry until step 14's backups anchor a floor, with a size alert. A graph log is needed only back to the oldest kept backup's `L0` (plus what lagging copies and running jobs need); until backups exist nothing anchors a trim, and trimming would lose point-in-time restore.

- **A hard limit with an alert (recommended).** An operator learns before the disk fills.
- **Unbounded (today).** Fine for dev, and a production risk for an active wiki.

---

## L3. Rows can differ while logs match

**Severity:** Low. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** No rule detects it. Sources: refill and replay bodies that write no log row, schema `ensure` applied outside the log during repair, an engine-version difference during an upgrade, and manual edits. A difference shows only when a later body is refused. A rolling upgrade is unspecified: the refused-body version check marks a copy `failed` for any refusal while versions differ, and that copy is never rebuilt.

**Fix.**

1. A sampled digest: at equal `applied_lsn`, compare row counts and a hash over an id range per table, on the 30 s sweep, a few ranges each time.
2. Write an upgrade order: the writer pauses repairs while node versions differ, and a version-failed copy is retried once versions match.

**Actual (L3):** Chosen [D15](#d15-row-checks-and-upgrades). `Writer::verify_rows(set)` compares each in-sync copy with a reference copy (the first in node order): for every data table, `count() GROUP ALL` and the first 50 rows by id, on the maintenance connections, and only while both copies stay at the same `(applied_lsn, applied_fence)`; a check that sees either move is dropped. `_repl*` and `_layout_commit` are not compared. A copy that differs is `failed` as `divergent` and repaired at once (a refill for a shard, a snapshot otherwise). The layout's probe runs it on the commit set and each shard every `REPL_VERIFY_MS` (30 s, `0` off). Upgrades: a copy `failed` as `version` is rechecked at the next claim (M2's repair queue) and by the row check; once its version matches an in-sync copy's, it is rebuilt. scale.md (refused body) writes the upgrade order. Tests: recover `rows_that_differ_are_found_and_rebuilt` (matching copies pass; a row edited on :28732 outside the log is found and :28732 is rebuilt), `a_version_failure_is_rebuilt_once_versions_match`, and `an_inherited_version_failure_is_left` (now with versions that really differ).

### D15. Row checks and upgrades

🟢 **Taken**. Chosen: sampled digests and a written upgrade order.

- **Sampled digests and a written upgrade order (recommended).** Slow drift is found, and an upgrade does not fail copies.
- **Refusals only (today).** No extra reads. Drift that no body touches stays forever.

---

## L4. `lost` can move a doc backwards

**Severity:** Low. **When:** Latent until step 13. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — divergence](../scale.md#divergence) ("the owner re-runs those jobs as a new lsn"). The contract does not say what a re-run writes.

**Example.** Job J1 for doc D is lost. Job J2 for D committed later on the reference. The owner re-runs J1's saved input, and D goes back to J1's version.

**Fix.** The `lost` contract states that a tag names work to re-derive from the current source (Venus: the doc at git HEAD), and a re-run is idempotent. Step 13's Venus hook follows it.

**Actual:** Docs only. The contract is on `Owner::lost` in hooks.rs and in scale.md (divergence). Venus's hook does nothing yet; step 13 implements it against this contract.

---

## L5. Refill holds the whole item table in memory

**Severity:** Low. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [scale.md — item table](../scale.md#item-table) ("`REPL_CATCHUP_BATCH` rows at a time"). Code: `read_item_table` pages by key and collects every row into one `Vec` before `refill` and `refill_one` filter by shard.

**Fix.** Filter, pack, and write each page as it is read. Only the last pack sets the cursor, so the cursor rule is unchanged.

**Actual:** `read_item_table` became `ItemPages`, which returns one key page (`REPL_CATCHUP_BATCH` rows) at a time. `build_copy` filters, packs, and writes each page before it reads the next; the cursor is set to `L0` in one body after the last page (it used to ride on the last pack), and the tail after `L0` follows. `Fill` keeps only `L0`, the head, and the tail, so a whole-shard refill reads the item table once per copy: more reads, bounded memory. Test: layout_live `paged_reads` now asserts the refill never held more than one page (2 rows, not the shard's 5); it fails when the pages are buffered first.

---

## L6. The age limit uses the writer's clock

**Severity:** Low. **When:** Live. **Status:** 🟢 **Done**. [Back to summary](#recover-spec-review)

**Where:** [step 9](./recover.md#9-retention). Code: `Mover::retain` builds the cutoff from the writer's clock and compares it with `_repl_log.at`, which the writer that issued each entry stamped.

**Example.** A new writer's clock is three hours ahead. Its first retention trims entries that are 21 h old, including ones a lagging copy still needs.

**Fix.** Compute the cutoff on the copy, inside the retention query (`time::now()` is allowed there, because retention is not a log body), or refuse to trim by age when the writer's clock differs from the copy's by more than a minute.

**Actual:** The first fix. `aged_through` asks for `at < time::now() - duration::from::secs(REPL_LOG_RETAIN_SECS)`, so the cutoff is the copy's clock, and the cut is the highest any answering copy reports (it was the first copy's, in set order, so a copy behind could hide it). Entries are still stamped by the writer that issued them; a writer whose clock ran ahead stamps them later, which only keeps them longer. Tests: recover `age_retention_uses_the_copys_clock` (:28732 behind, entries two hours old on the copies' clock and a one-hour limit: exactly those go), and the source check `age_retention_reads_the_copys_clock` in tests/layout.rs (no `SystemTime`, `epoch()`, or `iso_secs(` in the cutoff; the integration test alone cannot tell two clocks on one machine apart).

---

## L7. A timed-out maintenance read mishandles the shared socket

**Severity:** Low. **When:** Latent until graph trimming makes `trimmed_behind` do I/O every probe tick. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** Code: `cursor_answered` bounds the cursor read to `PROBE_DIAL` (400 ms) and disconnects the node's cached websocket on a timeout — the same socket that carries live writes and reads for every set on that node. `Mover::retain` bounds its delete to the same 400 ms and does *not* disconnect: a cancelled `DELETE` leaves the cached socket mid-query, and the next query on it can read a stale response (the bug recover step 9 fixed elsewhere by disconnecting).

**Example.** Graph trimming is on. A search node is busy and answers a cursor read in 500 ms. The probe disconnects its socket; the in-flight shard write on that socket fails with a transport error, the copy becomes `lagging`, and catch-up starts — caused by a read that only wanted the cursor. One slow minute per node turns into copy churn across every wiki that probes it.

**Fix.** Run maintenance reads (cursor, oldest-log, retention) on a separate connection per node, not the cached write socket, and disconnect uniformly on a cancelled query. A slow maintenance read then costs nothing but itself.

**Trade-offs.** One extra connection per node per process, held open.

**Actual:** `Cluster::maint_json` and `maint_raw` run maintenance queries on a second connection per node (`maint_conns`, its own dial count), bounded to 400 ms; any failure or timeout drops that connection, so a cancelled query never leaves a socket mid-query, and the socket live writes use is never touched. On them now: the shard cursor reads (`cursor`, `cursor_answered`), the oldest `_layout_commit` row, the epoch flip's history check, retention's deletes (which before did not drop a socket after a cancelled `DELETE`), and its age read. Test: layout_live `a_slow_maintenance_read_keeps_the_write_socket` (graph trimming on, :28731's maintenance reads slower than 400 ms: two probe ticks redial only the maintenance connection, writes go on, the write socket is never redialed); it fails when the maintenance reads share the write socket.

---

## L8. A Postgres restore stops every claim until the fence catches up

**Severity:** Low. **When:** Live, after a Postgres restore from an older backup. **Status:** 🟢 **Done**. Added 2026-12-02. [Back to summary](#recover-spec-review)

**Where:** [scale.md — writer takeover](../scale.md#writer-takeover). Code: `fence_read_set` reads a copy's stored fence and bails `fenced` when it is higher than the claim's fence (verified: no spin, the claim fails).

**Example.** Postgres is restored from last night's backup. The copies hold fence 40; the restored `repl_lease` hands out 31. The next claim reads a copy at fence 40, bails `fenced`, and `serve` fails to open that wiki. Each restart claims once more and moves the Postgres fence by one, so the wiki comes back after about ten restarts — by accident, if a supervisor keeps retrying.

**Fix.** When a claim meets a higher stored fence, it claims again in a loop until its fence passes every stored fence it met, then proceeds. The stored fence is only a high-water mark, and skipping past it cannot resurrect an old holder, because that holder's fence is below every copy it fenced.

**Trade-offs.** A few extra Postgres writes per claim after a restore. The alternative (documenting "restart N times after a restore") costs nothing in code and surprises every operator.

**Actual:** One write, not a loop: a claim that meets a higher stored fence fails with `StoredFence { stored }` (its text still says "fenced"). `Cluster::claim_with` and `Layout::open` (for the shard sets it attaches) call `Cluster::fence_past`, which runs `store::raise_fence`: `fence = GREATEST(fence, stored) + 1`, only while this holder holds the lease at the fence it has. Then they claim again, at most `FENCE_CATCH_UP_TRIES` (4) times. It logs that the fence was raised. Tests: recover `a_claim_after_a_postgres_restore_raises_its_fence`, layout_live `open_after_a_postgres_restore_raises_its_fence` (a shard copy stores 40; the open passes it). Both fail with the raise disabled.

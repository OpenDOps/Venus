# Recover step 5 review

This review covers the code that [recover.md](./recover.md#5-takeover) step 5 added: takeover (2026-11-24). Most of it is in `Writer::load_set`, `Writer::fence_read_set`, `reference_of`, and `Writer::prefix_of` in [writer.rs](../../../../crates/surrealastic/src/writer.rs), with the state read and the fence write in [link.rs](../../../../crates/surrealastic/src/link.rs) and the shard check in [layout.rs](../../../../crates/surrealastic/src/layout.rs). The rule it implements is [scale.md — writer takeover](../scale.md#writer-takeover). `fence_first` and `takeover` pass. The issues below are logic gaps those two scenarios do not reach, extra round trips on the claim path, and a gap in what `takeover` actually proves.

Code is referenced by function name, because line numbers move.

| # | Severity | Issue | Kind | Status |
| --- | --- | --- | --- | --- |
| [H1](#h1-a-failed-state-read-counts-as-an-empty-copy) | High | A failed state read counts as an empty copy | Correctness | Done |
| [H2](#h2-an-ack-1-claim-stops-at-the-first-copy-that-answers) | High | An `ack` 1 claim stops at the first copy that answers | Correctness | Done |
| [H3](#h3-a-lagging-shard-copy-that-is-ahead-is-not-the-reference) | High | A `lagging` shard copy that is ahead is not the reference | Correctness | Done |
| [H4](#h4-a-copy-at-the-head-stays-lagging-after-the-claim) | High | A copy at the head stays `lagging` after the claim | Correctness | Done |
| [N1](#n1-a-failed-shard-fill-downgraded-the-head-while-the-reference-still-answered) | High | A failed shard fill downgraded the head while the reference still answered | Correctness | Done |
| [H5](#h5-a-silent-shard-copy-is-left-out-and-the-next-entry-reuses-its-lsn) | High | A silent shard copy is left out and the next entry reuses its lsn | Correctness | Done |
| [M1](#m1-a-shard-is-caught-up-when-only-its-tip-fence-matches) | Medium | A shard is caught up when only its tip fence matches | Correctness | Done |
| [M2](#m2-the-fill-reads-a-copy-other-than-the-reference) | Medium | The fill reads a copy other than the reference | Correctness | Done |
| [M3](#m3-the-claim-can-wait-forever-on-a-node-postgres-already-calls-down) | Medium | The claim can wait forever on a node Postgres already calls down | Correctness | Done |
| [M4](#m4-the-fill-is-not-rechecked-before-the-claim-returns) | Medium | The fill is not rechecked before the claim returns | Correctness | Done |
| [N2](#n2-an-abandoned-tip-flapped-between-lagging-and-in_sync) | Medium | An abandoned tip flapped between `lagging` and `in_sync` | Correctness | Done |
| [N3](#n3-a-copy-at-the-head-lsn-with-a-different-fence-was-promoted) | Medium | A copy at the head lsn with a different fence was promoted | Correctness | Done |
| [L1](#l1-the-claim-fences-copies-one-at-a-time) | Low | The claim fences copies one at a time | Latency | Done |
| [L2](#l2-every-claim-scans-every-layout) | Low | Every claim scans every layout | Latency | Done |
| [L3](#l3-takeover-does-not-race-the-old-process) | Low | `takeover` does not race the old process | Coverage | Done |
| [N4](#n4-a-reference-read-error-in-prefix_of-was-not-a-prefix) | Low | A reference read error in `prefix_of` was "not a prefix" | Correctness | Done |

## Fix order

1. **H1.** A statement error must not be a position. This is the read every later decision uses.
2. **H2** with **H3.** The read set is every reachable copy when `ack` is 1, and a shard's reference is its highest valid tip, including a copy Postgres still calls `lagging`. **H5.** A shard copy that missed the claim still holds its tip. The next shard lsn stays queued until that copy answers or its node is removed.
3. **H4.** A copy the fence just confirmed at the head is a live target again. Without it, H3's lagging-ahead reference is skipped on the next write.
4. **M1** then **M2.** Decide "only behind" from the whole shorter log, and fill from the reference that decision named.
5. **M3** then **M4.** Do not wait on a node the table already calls down, and do not return with a copy still below the chosen head.
6. **L1** and **L2.** Overlap the reads and the fence writes, and stop scanning `layout_db` once per set.
7. **L3.** Make `takeover` fail if the old writer's in-flight send can still commit after the new fence.

---

## H1. A failed state read counts as an empty copy

**Severity:** High. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `repl_state_row` in `link.rs`. `Writer::fence_read_set` treats `Ok(None)` as applied 0 with nothing to fence.

**Example.** `ack` 1, two copies. :28731 holds entries 1..=5. The claim's `SELECT` on :28731 fails inside the response (the statement errors, the websocket call itself returns). :28732 holds 1..=3 and answers. The claim records :28731 as applied 0, stores no fence there, takes :28732 as the reference, and returns. The next write is lsn 4. :28731 still has the old fence, so the previous process can still commit on it.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as New writer
    participant A as :28731 (applied 5)
    participant B as :28732 (applied 3)
    W->>A: SELECT applied_lsn, applied_fence, fence
    Note over A: statement error, no value in the response
    Note over W: empty text → Ok(None) → applied 0, no row
    W->>B: SELECT … → applied 3
    Note over W: both "answered". Fence B only. Reference is B
    Note over A: fence unchanged. The old process can still commit
```

`conn.db.query` succeeds when a statement fails. `response_text` skips any value `take` rejects, so the text is empty and `repl_state_row` returns `Ok(None)`. That is the same result as a database that does not exist yet, which `Layout::open` really does see, because it claims before `ensure` creates `_repl:state`. A copy that has a log is then counted in the read set, skipped by `advance_fence`, and can lose the reference to a copy that is behind it.

**Fix.** Separate "no row" from "the read failed".

1. `repl_state_row` calls `check()`. A successful `NONE` is `Ok(None)`. A statement error is `Err`.
2. In `fence_read_set`, "does not exist" stays "no row": applied 0, nothing to fence. `Layout::open` still claims before `ensure`.
3. Any other error is not an answer. The copy is not given applied 0, and it is not left out of the fence write while the claim continues (see H2 for how long the claim waits).

A test needs a one-shot failure of this `SELECT` on :28731 while :28732 is behind. The claim must not return until :28731 has been read or is actually unreachable, and it must not report :28731 as applied 0.

**Actual:** `repl_state_row` calls `check()`. A successful empty/`NONE` response is `Ok(None)`. `does not exist` is also `Ok(None)`, so `Layout::open` still claims before `ensure`. Any other statement error is `Err`. `state_answer` in `writer.rs` treats `Err` as not an answer (the copy is not given applied 0); a missing database stays no row. Tests: `a_failed_state_read_is_not_an_empty_copy` (source: a throw is not applied 0, a missing database is); `missing_ns_or_db_is_not_a_failed_read`; `repl_state_row_checks_the_response`; recover `failed_state_read_is_not_an_empty_copy` (throw on :28731 after lsn 3, `Err` not empty, the next read is still applied 3). The claim-level wait until :28731 is actually read is [H2](#h2-an-ack-1-claim-stops-at-the-first-copy-that-answers).

---

## H2. An `ack` 1 claim stops at the first copy that answers

**Severity:** High. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `read_set_need` and the retry check in `Writer::fence_read_set`.

**Example.** Search set, `ack` 1, both nodes up. :28731 holds 1..=5. The claim's dial to :28731 fails once. :28732 holds 1..=3 and answers. `read_set_need(1, 2, 1)` is 1, which is already satisfied, so the loop does not try :28731 again. The reference is :28732 at 3. :28731 is not fenced. The new writer appends lsn 4 from the lower tip.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as New writer (ack 1)
    participant A as :28731 (applied 5)
    participant B as :28732 (applied 3)
    W--xA: conn fails
    W->>B: SELECT … → applied 3
    Note over W: one answer fills the read set
    W->>B: UPDATE fence, applied_lsn still 3
    Note over W: reference B, head 3. A is not in the read set
```

[scale.md — writer takeover](../scale.md#writer-takeover) reads every reachable copy when `ack` is 1, and waits when fewer than that answer. `copies − ack + 1` applies only when `ack > 1`. `read_set_need` waits only while `answered == 0`. The moment one copy answers, the need becomes that count, so a copy that missed this pass is never required. A node that is actually down should not block the claim (see M3). A node that failed one dial, while the other answered, is currently treated as down.

**Fix.** For `ack` 1, the read set is every copy that answers. Retry a copy that failed this pass. Stop waiting for it only once it is unreachable (the dial fails across the attempts, not once). Then fence that set and choose the reference, as the step already does when both answers arrive together.

`fence_first` stays the both-up case. Add a case where :28731's first state read fails and the second succeeds, with :28731 ahead of :28732: the claim fences both, and the head is :28731's tip.

**Actual:** `read_set_need(1, n)` is `n` (every copy). `fence_read_set` retries a copy that misses a pass. After two failures, and only once another copy has answered, that copy is unreachable and is left out so a down node does not block. Live `write` is unchanged: `ack` 1 still returns on one commit. Tests: `read_set_is_a_quorum_and_skips_a_lagging_reference`; recover `ack_1_claim_reads_every_reachable_copy` (`ack` 1, :28731 at 4, :28732 at 3, one-shot throw on :28731: both fenced, head 4, next write is 5).

---

## H3. A `lagging` shard copy that is ahead is not the reference

**Severity:** High. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `reference_of`. The `lagging` bit is `repl_copy.state` from Postgres, copied onto `Seen.pg_state` in `fence_read_set`. The position is the `_repl:state` just read.

**Example.** Shard, `ack` 1. The writer sends entry 5. :28732 commits it and the reply is lost, so `settle_late` marks :28732 `lagging`. :28731 is `in_sync` at 4. A new process claims. Both copies answer. `reference_of` sees one non-lagging copy, which is enough for `ack` 1, and drops :28732. The head is 4. :28732's applied 5 is not behind that head, so nothing is filled. Entry 5 was the ack. The new writer continues from 4, and step 8 would refill :28732 from the commit set, wiping a projection that followed an acked commit.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as New writer
    participant A as :28731 in_sync, applied 4
    participant B as :28732 lagging, applied 5
    W->>A: fence write, applied stays 4
    W->>B: fence write, applied stays 5
    Note over W: enough others answer, so B cannot be the reference
    Note over W: head 4. B is ahead, so no catch-up
```

On a set that is not a shard, a `lagging` copy stays out of the reference while enough others answer. That part matches the rule: an entry the read set can ack without is left divergent. On a shard, `ack` is 1 and every entry follows an acked commit, so the higher copy is the valid history and the lower one is only behind. `reference_of` applies the same filter to both. `lagging` is not "lower lsn": a lagging copy that is actually behind still loses `max(applied_lsn)`.

A copy that **does not answer** is not this issue. H2 leaves it out of the read set; the remaining copy is the reference. Repairing the missing acked shard entry from the commit set is [step 8](./recover.md#8-shard-repair) (Acked copy gone). Do not roll `applied_lsn` back.

**Fix.** Choose the shard reference from `(applied_lsn, applied_fence)` of the copies that answered, including a copy Postgres calls `lagging`. Keep the `lagging` exclusion for a set that is not a shard. `refused` and `failed` still never win. The fill then catches the lower copy up, which is the shard case step 5 describes. If that fill fails (the reference stops answering), do not keep the higher head: continue from the remaining copy and leave replay from `_layout_commit` to step 8.

Test on a layout shard, `ack` 1: commit one entry on :28732 only, leave `repl_copy.state = lagging` there, :28731 one behind and `in_sync`. The claim's head is :28732's tip, and :28731 receives that entry. :28732 is not left for a refill. A vanished :28732 belongs in step 8, not here.

**Actual:** `reference_of` takes whether the set is a shard. On a shard the highest `(applied_lsn, applied_fence)` wins, including a copy Postgres calls `lagging`. A lagging copy that is actually behind still loses. On any other set the old exclusion stays. `refused` and `failed` never win. `load_set` marks every read-set copy at that head `in_sync` before the fill, so the catch-up reads the reference rather than a lower `in_sync` copy. If that shard fill fails, the head moves to the highest remaining copy and the abandoned tip goes back to the Postgres state it had; replay from `_layout_commit` stays step 8. Test: layout_live `lagging_ahead_shard_is_the_reference` (one entry only on :28732, that copy `lagging`, :28731 one behind and `in_sync`: the claim fills :28731 to :28732's tip, :28732 is `in_sync`, and the next write reaches :28732).

---

## H4. A copy at the head stays `lagging` after the claim

**Severity:** High. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::load_set` copies `repl_copy.state` onto each `CopyRt` and never resets it. `Writer::write` sends only to a copy whose in-memory state is `in_sync`.

**Example.** `ack` 2, two copies. :28732 committed the last acked entry, its reply was lost, and `settle_late` marked it `lagging`. :28731 is `in_sync` at the same lsn, then goes down. A new process claims, fences :28732, and takes it as the reference. The claim returns. The first write skips :28732 because it is still `lagging`, finds no `in_sync` target, and returns "no in-sync copy". The copy that just confirmed the fence at the head is not sent the new entry.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as New writer
    participant B as :28732 lagging, applied = head
    W->>B: fence write, applied unchanged
    Note over W: reference B, CopyRt.state still lagging
    W->>W: write → skip lagging, no in-sync copy
```

The Postgres `lagging` bit is about the previous writer's live stream. After the fence confirms this copy at the chosen head, it is a live target again. `load_set` already uses that position for `head`. It then leaves the copy out of `write` until a later catch-up `finish` or `revive` sets `in_sync`, and neither of those runs for a copy that is not behind.

H4 still stands after H3. On a shard, H3 may choose a lagging-ahead copy as the reference. Without H4 the next write skips it; if the other copy is still behind, that write hits `gap` or "no in-sync copy". The behind copy stays `lagging` until its fill finishes. If H3's fill fails and the claim falls back (step 8), H4 applies to whoever is actually the head.

**Fix.** After the reference is chosen, a copy in the read set whose `applied_lsn` equals the head and that is not `refused` or `failed` is `in_sync` in memory and in `repl_copy`. A copy that is behind stays `lagging` until its fill finishes, as today.

Test `ack` 2: both copies at the same lsn, :28732 `lagging` in Postgres, :28731 paused. The claim returns, and the next write commits on :28732. The H3 shard test also fails without this: after :28732 is the reference at 5, the next write must be sent to :28732.

**Actual:** After the reference is chosen, `promote_at_head` sets every read-set copy whose `applied_lsn` equals the head, and that is not `refused` or `failed`, to `in_sync` in memory and in `repl_copy`. A copy behind the head stays `lagging` until its fill finishes. Test: recover `copy_at_the_head_is_a_live_target` (`ack` 2, both at lsn 3, :28732 `lagging` in Postgres: the claim returns with :28732 `in_sync`, :28731 drops the next write, and that write still commits on :28732). The H3 shard test checks the same promotion on the lagging-ahead reference.

---

## N1. A failed shard fill downgraded the head while the reference still answered

**Severity:** High. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** the fill loop in `Writer::load_set`. Found on the H3/H4 revalidation: the H3 fallback fired on any `catch_up_copy` error, not only on a dead reference.

**Example.** Shard, `ack` 1. :28732 is the reference at 5 (Postgres `lagging`), :28731 is at 4 and `in_sync`. :28731 dies during its fill. The error is the target's, but the claim downgraded the head to 4, promoted the dead :28731 `in_sync`, and put the healthy :28732 back to `lagging`. The first write failed (`acked 0 of 1`), then :28732 flapped: the probe revived it through a no-op catch-up (`applied 5 >= to 4` returns `Ok`), the next write at lsn 5 got `divergent` from the guard (`$sl > $prev`) → `lagging` → repeat. A permanent write outage, with the acked tip reachable the whole time.

**Data flow.** `catch_up_copy(:28731)` → transport Err → `fill_failed` → head 4 → `promote_at_head` marks the dead target `in_sync` → `restore_abandoned` demotes the live reference.

**Fix.** On a shard fill error, re-read the reference (`answers`). If it still answers, the copy being filled is the problem: keep the head, leave that copy `lagging`, and let the probe retry the fill. Fall back to the remaining copies only when the reference stopped answering.

**Actual:** `answers` runs one state read on the reference after a failed shard fill. A fill error with an answering reference keeps the tip; the claim returns with the behind copy `lagging`. Test: layout_live `a_failed_fill_keeps_an_answering_reference` (:28731 drops the fill, :28732 answers: the head stays 2, :28732 is `in_sync` and takes the next write at lsn 3, :28731 is filled by `catch_up` once the fault clears).

---

## H5. A silent shard copy is left out and the next entry reuses its lsn

**Severity:** High. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::fence_read_set` drops a copy after two missed passes (H2), and `reference_of` then picks the highest tip among the copies that answered. The next shard apply uses `head + 1`. A copy that missed the claim is not in that choice. Layout apply does not look back at it.

**Example.** Shard, `ack` 1. :28732 has committed entry 4 under fence 1 (heading Foo, version 1). Pause :28732. A new process claims. :28732 misses both passes. The reference is :28731 at 3. The claim returns. The next commit replaces Foo with version 2 and lands on :28731 as entry 4 under fence 2. Resume :28732. Both copies are at lsn 4 with different fences. The guard answers `divergent` either way: :28732 is already at 4, and replaying :28732's entry onto :28731 would put Foo version 1 back over the commit that replaced it. [Step 8](./recover.md#8-shard-repair) empties :28732 and refills the shard from `_layout_item`.

The same pause, with :28732 answering the claim, does not do this. H3 takes its tip as the reference, :28731 replays entry 4, and the next commit is entry 5 on both. The fence stops the old process from appending. It does not erase entry 4, which is already on disk. `repl_copy.applied_lsn` is not a substitute for the answer: it moves on state changes and on the 30 s sweep, so it can sit below the tip the disk holds.

**Data flow.**

```mermaid
sequenceDiagram
    participant W as New writer
    participant A as :28731 at 3
    participant B as :28732 paused, entry 4 fence 1
    W->>A: fence, applied stays 3
    W--xB: two state reads, no answer
    Note over W: head 3. B is left out
    W->>A: entry 4, fence 2, Foo version 2
    B-->>W: resumes, applied 4 fence 1
    Note over W,B: divergent. Step 8 refills B
```

**Fix.** A shard copy that did not answer the claim is unseen. The claim still returns, and the commit set still acks. A down node must not hold the lease (M3). No new lsn is issued on that shard while any of its copies is unseen and its node is not `removed`. Those commits stay on the shard queue.

When the unseen copy answers, choose the reference again the way H3 does: highest `(applied_lsn, applied_fence)` among the copies that answered, including one Postgres calls `lagging`. Catch every other copy up from that log, then drain the queue as the next lsn. In the example, :28732 stays the reference at 4, :28731 replays Foo version 1, and Foo version 2 is entry 5 on both. Nothing is refilled.

A node that is `removed` is no longer unseen. The remaining copy may advance, and a replacement copy is a new empty database. If the retired volume is later attached as the same copy, its tip can still disagree with the lsn the survivor has since written. That return is the step 8 refill. Do not roll `applied_lsn` backwards to make room for it.

Test the example: pause :28732 after entry 4, claim, write the replacement commit. The commit set acks. :28731's shard log does not gain an entry 4. Resume :28732. It is the reference, :28731 receives entry 4 under fence 1, and the queued commit is entry 5 on both copies, with the same fence. No refill runs.

**Actual:** A shard copy that misses the claim is `unseen` on the set. `Writer::write` calls `admit_unseen` before it issues an lsn. A copy that still does not answer, and whose node is still in the set, leaves the commit on the shard queue. When it answers, the highest `(applied_lsn, applied_fence)` becomes the head, the other copies catch up from that log, and the queued commit is the next lsn. The probe does not catch an unseen copy up to the lower head. A node that has left the set, or whose `repl_node.state` is `removed`, is no longer unseen. Test: layout_live `a_silent_shard_copy_keeps_its_lsn`. A held state read stands in for the pause, because a paused container hangs the read (M3). :28732 is ahead, the claim does not see it, the next commit acks, and :28731's log does not grow. After the hold lifts, :28731 replays :28732's tip under the old fence and both copies take the queued commit at the next lsn under the new fence. No snapshot runs.

---

## M1. A shard is caught up when only its tip fence matches

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::prefix_of`.

**Example.** Shard copies. :28731's log is `(1, fence 1), (2, fence 1), (3, fence 1), (4, fence 2)`. :28732's log is `(1, fence 1), (2, fence 9), (3, fence 1)`. The claim takes :28731 as the reference. `prefix_of` reads `_repl_log:3` on :28731, sees fence 1, and treats :28732 as a prefix. `catch_up_copy` then replays :28731's tail onto :28732. The copies differ at lsn 2. That is divergence, which step 5 leaves for step 8 and does not repair from the other shard's log.

**Data flow.** `load_set` → `prefix_of` → `log_fence(reference, behind.applied)` → compare to `behind.applied_fence` → on match, `catch_up_copy`.

A shorter log is a prefix only when every `lsn` it holds carries the same fence on the reference. Applied 0 is a prefix (there is no row to disagree). One matching tip does not say that about lsn 2.

**Fix.** Read the reference's `_repl_log` from 1 through the shorter tip (one range read, not one row) and compare each fence with the shorter copy. Any missing row or different fence is not a prefix: skip the catch-up and leave the copy for step 8. A connection error on that read is not a match.

Test with two shard copies that share a tip fence and differ at an earlier lsn. The claim must not send the reference's later entries to the shorter copy. A real prefix (the shorter log is a leading slice of the longer one) still fills.

**Actual:** `prefix_of` reads `_repl_log` from 1 through the shorter tip on the reference and on the shorter copy, one range read each, and compares every fence. A missing row or a different fence is `Divergent`: the claim skips the catch-up and marks the copy `failed`, so the probe does not replay the tail. A reference that cannot be read is `ReferenceGone`. A shorter copy that cannot be read is not treated as a prefix. Applied 0 stays a prefix. Test: layout_live `a_shard_prefix_is_the_whole_shorter_log`. Both copies share entries 1..=3; :28731 alone has entry 4. The claim fills :28732. After :28732's lsn 2 is given fence 9 and its tip is put back at 3, the next claim leaves :28732 at 1..=3 with that fence, marks it `failed`, and the following write lands only on :28731.

---

## M2. The fill reads a copy other than the reference

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::load_set` catches up toward `head`, which is the reference. `Mover::start` picks the source with `max_by_key(|(in_sync, applied)|)`, so `in_sync` beats a higher `applied`.

**Example.** `ack` 2, three copies. One is `in_sync` at 4. Two are `lagging`, at 9 and at 3. Not enough non-lagging copies answer, so `reference_of` may take the copy at 9, and the head is 9. The fill of the copy at 3 then prefers the `in_sync` copy at 4 as its source. That source has no entry 5. Catch-up waits `SOURCE_WAIT` (8 s) and fails, and `load_set` returns the error, so the claim fails on a set whose reference was readable.

**Data flow.** `load_set` sets `head` from the reference → `catch_up_copy` → `Mover::start` chooses a different copy → `LaneCopy::catch_up` reads `_repl_log` there → empty read, source applied below `from` → sleep until `SOURCE_WAIT` → `catch-up source has no entry`.

The reference is the log the fill is supposed to read. Preferring `in_sync` is right when that copy is at the head. It is wrong when the head is a `lagging` copy that this claim just accepted as the reference.

**Fix.** Pass the reference `(node, url)` into the catch-up job that `load_set` starts, and read `_repl_log` from that copy. Leave `Mover::start`'s own choice for a later gap, where there is no chosen reference. The job's `to` is still the head.

Test the three-copy case above, with the probe interval long so a retry cannot hide the wait. The claim returns without the 8 s failure, the copy at 3 reaches 9, and those entries are the ones from the copy at 9.

**Actual:** The catch-up job `load_set` and `admit_unseen` start is given the reference `(node, url, applied)`. That job reads `_repl_log` there. `Mover::start` still chooses its own source when the caller passes none: a later gap, the probe, and `rederive_head`. The job's `to` is still the head. Test: recover `the_fill_reads_the_reference`. `ack` 2, three copies. :28731 is `in_sync` at 4, :28732 is `lagging` at 9, the graph copy is `lagging` at 3. The claim returns in well under 8 s. The graph copy and :28731 both end at 1..=9, and each fence on the graph copy is :28732's.

---

## M3. The claim can wait forever on a node Postgres already calls down

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::fence_read_set` retries until `read_set_need` is met. It does not look at `repl_node.state`. `Cluster::conn` returns the cached websocket with no timeout of its own. `load_set` has no overall limit.

**Example.** `ack` 2, two copies. :28732 is `down` in `repl_node`. The websocket to it is still in the cache and the next query hangs. `read_set_need` is 1, so the loop waits for that one answer. :28731 is up and would be enough. The claim never returns, and every later `claim` of that lease waits the same way. The set's monitor (step 11) never gets a writer.

**Data flow.** `load_set` → `fence_read_set` loop → `cluster.conn` of a `down` node → query does not return → 20 ms sleep is never reached → claim holds the lease until the process is killed.

The step's "that set's writes wait" is for a live copy that has not answered yet. A node the table already calls `down` or `removed` is [step 11](./plan.md#11-step-monitor) and [step 12](./plan.md#12-step-third-node). Fencing it is not required, and hanging on it is not "writes wait": the claim never hands a `Writer` back.

**Fix.** Skip a copy whose `repl_node.state` is not a live state (`ready` / in service). Bound each state read (the same connect timeout the probe uses). After that bound, the copy is not an answer for this pass. If the remaining live copies still cannot fill the read set, then wait and retry, as the step says.

The `lease` live test (zero copies) stays an immediate return. A two-copy set with one node `down` in Postgres claims from the other copy.

**Actual:** `fence_read_set` reads only nodes whose `repl_node.state` is `up`, `suspect`, or `draining`. `down` and `removed` are not dialed, and a shard copy on one of those nodes is not `unseen`. Each dial, state read, and fence write in that loop is bounded by `PROBE_DIAL` (400 ms, the probe's connect timeout). A read that does not return is not an answer for that pass; if the live copies still cannot fill the read set, the claim waits and retries. An empty live set returns at once, so the zero-copy lease claim is unchanged. Test: recover `a_down_node_does_not_hold_the_claim`. `ack` 2. :28732 is `down` and its cached state read waits until released. The claim returns from :28731 in under 2 s, :28732's fence is untouched, and the waiting read is never entered.

---

## M4. The fill is not rechecked before the claim returns

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::load_set` sets `head` from the reference, then walks the read set once. A copy is filled only when `row.applied < head` at that moment. There is no second pass.

**Example.** Two copies, both in the read set. The first fence pass confirms :28732 at 5. :28731 then moves (a late commit from the dying process lands before its fence write), so the loop retries. The next pass confirms :28731 at 6 as the reference. :28732's row in that pass still shows 5, so it is queued for catch-up — unless that pass's `seen` list dropped :28732 because its re-read failed (`again = true; break`), in which case the confirmed list is discarded and the next successful pass can return a read set that no longer includes :28732. The claim then returns with head 6 and :28732 still at 5, no catch-up running. The first write gets `gap` and starts a probe-driven fill instead of the fill the step required before any new lsn.

**Data flow.** `fence_read_set` (a moved row restarts the whole set) → `reference_of` → insert `SetRt` → one loop over `read` → return.

The step is: store the fence, choose the reference, then fill every other copy in that stable read set before any new lsn. A copy that answered, was fenced, and is behind that head must be in that fill. Returning with it still behind, and relying on a later `gap`, is the pre-step-5 path.

**Fix.** After the fills, read `_repl:state` of each copy in the read set that is not `refused` or `failed`. If any is still below the head, catch it up (or fail the claim). Do not return while a copy that was in the stable read set is behind the chosen head.

`takeover` already checks that :28732 reached 4. Add a case where the second copy is in the read set at claim time and still below the head when `load_set` would have returned: the claim must not return until that copy is filled.

**Actual:** After the fill loop and any shard fallback, `recheck_fill` reads `_repl:state` of each copy in the stable read set that is not `refused` or `failed`. A live `applied_lsn` still below the head is caught up from the copy that holds `(head, head_fence)`. A shard still runs the whole-log prefix check; a divergent copy is `failed` and left there. A plain-set fill that errors is retried by that pass, and the claim fails when the copy is still below afterwards. On a shard, a copy that will not take the fill leaves the head where it is while the reference still answers (N1). A re-read that does not return keeps the fence snapshot; only a live position below the head starts another fill. Test: recover `the_claim_fills_a_copy_still_behind`. `ack` 1. The first fill send to :28732 is dropped once, so the first pass leaves it at 3. The probe is off. The claim returns in well under 8 s with :28732 `in_sync` at 1..=4, and the next write is 5. `takeover` still covers the fill that succeeds on the first pass.

---

## N2. An abandoned tip flapped between `lagging` and `in_sync`

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `LaneCopy::catch_up` returns `Ok` at once when the copy's `applied` is already at or past the job's `to`, and `finish` then marks the copy `in_sync`. Found on the H3/H4 revalidation: after a shard fallback, the copy that held the abandoned tip was left `lagging` with `applied` above the head.

**Example.** The reference dies mid-fill; the head falls back to 4 while the abandoned copy holds lsn 5 under the old fence. The probe starts its catch-up to `to = 4`; `applied 5 >= 4` is an instant success, so the copy is `in_sync` again. The next write at lsn 5 gets `divergent` from the guard (`$sl > $prev`, or `$saf != $prev_fence`) — `Reply::Out` marks it `lagging`, and the probe revives it on the next tick. A permanent flap, one Postgres churn per write, and between revival and the next write the routers read a tip the new history rewrote. The same flap already existed for any ahead copy; the H3 fallback opened a new path into it.

**Data flow.** probe → `start_catch_up` → `applied >= to` → `Ok` → `finish` `in_sync` → live write → guard `divergent` → `mark_lagging` → probe.

**Fix.** After a fallback, a copy that still holds the abandoned tip — `applied` above the new head, or at the head lsn with a different fence — is `failed`, in memory and in `repl_copy`. The probe skips `failed` (repaired, not caught up), readers skip it, and it cannot be a catch-up source. A dead reference that merely ties the new head is `lagging`, not a write target. Replay from `_layout_commit` (step 8) repairs it.

**Actual:** `restore_abandoned` quarantines those copies as `failed`. Test: layout_live `a_gone_reference_abandons_the_tip` (:28732 is killed once the claim chose its tip: the claim returns with head 1 on :28731, :28732 is `failed`, the next write is :28731's lsn 2 under the new fence, nothing is sent to :28732, and its log still holds the abandoned entry after a restart).

---

## N3. A copy at the head lsn with a different fence was promoted

**Severity:** Medium. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `promote_at_head` compared `applied_lsn` only. Found on the H3/H4 revalidation.

**Example.** Both copies report lsn 4. :28731 holds it under fence 2 (rewritten by the previous takeover), :28732 under fence 1. The reference is :28731 (the higher fence). `promote_at_head` put :28732 `in_sync` too: it became a write target and, worse, a catch-up source candidate — `Mover::start` ties `(in_sync, applied)` between the two, and HashMap order decides. A behind copy could have been filled with the divergent entry, spreading the divergence before any guard saw it.

**Data flow.** `reference_of` (fence tie broken) → `promote_at_head` (fence ignored) → `Mover::start` source `max_by_key(in_sync, applied)`.

**Fix.** Promote only when `(applied_lsn, applied_fence)` equals the head. A copy at the head lsn with a different fence is divergent: `quarantine_divergent_tips` marks it `failed` before the fill, so it is neither a target nor a source. Step 7 (step 8 for a shard) repairs it.

**Actual:** `promote_at_head` takes `head_fence`; `quarantine_divergent_tips` runs on the claim path before the fill. Tests: recover `a_divergent_tip_is_quarantined` (:28732's tip rewritten at the same lsn: the claim marks it `failed`, the next write lands only on :28731); the `reference_of` unit test gains the fence-tie case.

---

## L1. The claim fences copies one at a time

**Severity:** Low. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::fence_read_set`.

**Example.** Two copies, both up, nothing moving. The claim reads copy A, reads copy B, updates A, re-reads A, updates B, re-reads B: six surreal round trips, serial, before it knows the reference. If A's `applied_lsn` moves, the loop drops B's confirmation, sleeps 20 ms, and repeats all six. `Layout::open` does this for the commit set and again for every shard.

**Data flow.** `fence_read_set` (serial read, serial fence, serial re-read; on retry `sleep` 20 ms and start over) → `prefix_of` and `catch_up_copy` per behind copy, also serial.

The fill has to finish before the claim returns. The fence writes do not have to wait on each other, and a row that already shows the new fence does not have to be written again.

**Fix.**

1. Read every copy's `_repl:state` together, then run the fence updates together, then re-read together.
2. When one row moved, re-read that copy on the next pass. Do not sleep before a re-read that is already due. Do not send the fence write again to a copy that already shows this fence and the same `applied_lsn`.

No new scenario. `fence_first` and `takeover` still pass, and a layout open still claims each shard.

**Actual:** `fence_read_set` reads the copies still awaiting this fence together, writes the fences that are still behind it together, then re-reads those together. A copy whose read already shows this fence at that `applied_lsn` is not written again. A copy whose `applied_lsn` moved is read on the next pass with no sleep, and the copies already confirmed stay confirmed. A fence write that does not return is retried; it is not two state-read misses, so an `ack` 1 claim does not drop that copy. `fence_first` and `takeover` pass, and a layout open still claims each shard.

---

## L2. Every claim scans every layout

**Severity:** Low. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `layout::is_shard_set`, called from `Writer::load_set` for every set, including a plain scratch set. A Postgres error from that query fails the claim (`is_shard_set(...)?`).

**Example.** A recover test claims a plain set `r{uuid}`. `load_set` loads every `layout_db` row and walks every `(db_id, epoch, shard)` string to decide the set is not a shard. If `layout_db` is momentarily unreadable, that claim fails even though a plain set has nothing to do with layout. `Layout::open` repeats the full scan once per shard.

**Data flow.** `load_set` → `is_shard_set` → `SELECT db_id, epoch, shard_count, shard_count_next FROM layout_db` → compare `shard_set_id` for `0..count` and `0..next`.

A plain set id (`r…`) cannot be a shard. A shard id is `{db_id}:{epoch}:{shard}`. The claim does not need every layout in the database to tell those apart.

**Fix.** Skip the query when the set id cannot be a shard. Otherwise look up that `db_id` and compare the epoch and the shard index (one indexed row, not a full scan). A layout query error on a plain set must not fail the claim.

No new scenario. Existing layout opens and `is_shard_set` unit coverage still decide shard vs commit vs plain.

**Actual:** `shard_set_parts` accepts only `{db_id}:{epoch}:{shard}`. A plain id and a commit id (`{db_id}:commit`) return false with no query, so a `layout_db` error cannot fail that claim. A shard id reads the one `layout_db` row for that `db_id` and compares the epoch and the index with `shard_count` and `shard_count_next`. Tests: `a_plain_id_is_not_a_shard`, `a_shard_row_matches_its_epoch_and_index`. Layout opens still claim each shard.

---

## L3. `takeover` does not race the old process

**Severity:** Low. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `takeover` in `tests/recover.rs`. The scenario in [recover.md](./recover.md#5-takeover) is: stop the writer after :28731 committed an entry and before :28732 did. A second process claims, fences both copies, and fills :28732.

**Example.** The test faults :28732 with `DropConnection`, waits until Postgres marks it `lagging` and its applied lsn is still 3, then `stop_renew`, expires the lease, drops the old `Writer`, and claims. By then write 4 has fully settled on the old process: `settle_late` has already marked B `lagging`. The new fence never races an in-flight send from the dying writer. `fenced` in `live.rs` covers the guard after a second claim, with both copies already at the same lsn, so there is no fill and no late commit.

**Data flow.** old `write(4)` → A commits, B transport-miss → `settle_late` marks B `lagging` → drop old writer → new `claim`.

The fence exists so a late commit from the dead process either lands before the fence write (and shows up in the re-read) or conflicts with it. The test never leaves that send in flight.

**Fix.** Keep the documented `takeover` checks (new fence on both copies, `applied_lsn` of the reference unchanged, :28732 filled with the old-fence entry). Drive the stop from an in-flight send, not after `lagging` is stored: for example leave the old writer alive with write 4 still queued to :28732, expire the lease, claim, and assert that :28732 either took 4 under the old fence before the new fence, or refused it `fenced` and then received it from the fill. Do not add a third scenario; this is the same Takeover case with the race the step names.

**Actual:** `takeover` holds the send to :28732. `ack` 1 returns once :28731 has entry 4, and :28732 is still `in_sync` at 3 with that send waiting. The old writer stays alive. The claim stores the new fence while the send is held, then the send is released: the late apply is refused `fenced` (the old writer stops) and the fill delivers entry 4 under the old fence. Both copies show the new fence, :28731 stays at applied 4, both logs are 1..=4, and the next write is 5.

---

## N4. A reference read error in `prefix_of` was "not a prefix"

**Severity:** Low. **Status:** Done. [Back to summary](#recover-step-5-review)

**Where:** `Writer::load_set` calls `prefix_of` on the shard reference for every commit entry after `head`. Found on the H3/H4 revalidation: `prefix_of` returned `Ok(false)` on any error, including a dead connection.

**Example.** The reference dies between the fill loop and the prefix check. `prefix_of`'s state read failed, the claim treated the log as diverged, skipped the fill entirely, kept the dead node as head, and left the behind copy `lagging` for the probe. `log_fence` errors likewise failed the whole claim even when they just meant the reference was gone.

**Data flow.** `prefix_of(reference, commit_lsn)` → conn Err → `Ok(false)` → skip fill, return with the dead reference as head.

**Fix.** `prefix_of` returns a three-way `Prefix`: `Yes`, `Divergent`, `ReferenceGone`. `ReferenceGone` moves the claim to the same fallback as a failed fill: the head moves to the highest remaining copy, and its `lagging` copies are filled. `log_fence` errors map to `ReferenceGone` instead of failing the claim.

**Actual:** covered by `a_gone_reference_abandons_the_tip` — the kill can land before the prefix check or during the fill; both take the same fallback.

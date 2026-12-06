# Review reference: role checklists, rubrics, and conventions

Used by [SKILL.md](SKILL.md). Hand each role agent only its own checklist, the rule inventory, and the code map — never conclusions from another pass. The security checklist here is the short lens for a step review; the full attack-class list, the hunter and verifier briefs, and the security severity rubric live only in [security-audit-review/reference.md](../security-audit-review/reference.md).

---

## Role 1: Architect

Goal: verify the system design, data flows, state machines, and invariants against the plan and design docs, and find logical mistakes, contradictions, and scaling limits.

### Checklist

1. **Spec conformance and contradictions.**
   - Every Work bullet, Exit criterion, and Do-not rule maps to an enforced code path, not a convention or comment.
   - Rules added by earlier steps still hold once later steps run at the same time (e.g., retention vs. catch-up, placement vs. takeover, monitor vs. writer probes).
   - No silent doc/code drift (e.g., doc says "join by snapshot", code replays from lsn 1; doc says "reads continue", code blocks startup before starting the router).

2. **State machines and transitions.**
   - Enumerate every state of every stateful entity (node, copy, job, lease, epoch, build slot) and every transition between them.
   - Look for **dead states** (entered on a failure or partial step with no retry or transition out — e.g. `failed` after a switch, stray `joining` copy, permanently `draining` node).
   - Look for **illegal or split-brain transitions** (memory state diverging from persisted state; Postgres updated without memory or memory without Postgres; stale holder overwriting a new holder's state).
   - Check every failure / abort / restart point mid-transition: what is left on disk, in Postgres, and in memory if the process crashes between step `k` and step `k+1`?

3. **Data flows, ordering, and ownership.**
   - Single source of truth for every piece of state; verify who owns writes to each table/store and whether any other component mutates it without the owner's lease or fence.
   - End-to-end write order, read freshness (`min_lsn` / `min_commit`), queue draining vs. live writes, replay idempotency, and out-of-order / late replies.
   - Quorum and takeover math: which copies count toward read/write quorums (empty, `joining`, `lagging`, `down`, `refused`, `failed`), whether `copies - ack + 1` truly overlaps every acked write, and whether any head-derivation path bypasses the quorum rule.

4. **Scaling and operational limits.**
   - What grows linearly with history, workspace count, shard count, or node count (untrimmed logs, whole-log reads, per-workspace listeners/connections, unbounded in-memory queues, disk spooling on the writer host)?
   - Multi-host / TLS / DNS assumptions vs. dev loopback assumptions (hard-coded loopback addresses, IP-literal-only probes, plaintext health checks, default credentials).
   - Graceful shutdown (`SIGTERM`, lease release) and standby failover / re-claim symmetry.

5. **Test coverage audit.**
   - Map each Test scenario in the plan to its test function and check whether the assertion actually proves the Pass condition (data survival vs. metadata only, timing/sleep-as-proof races, untested fault branches).

---

## Role 2: Security lens (short form)

Goal: find the security issues a step review can see from the step's own code: inputs that reach a query, a parser, a store, or a state machine without a guard, and inputs that leave the system stuck. This is the lens for a step review; it is not the full audit.

The long checklist — every attack class with its sinks, the hunter and verifier briefs, the severity and CVSS rubrics — lives in [security-audit-review/reference.md](../security-audit-review/reference.md) and is the only copy. Read it when this lens turns up more than a couple of findings, or when the step changes a trust boundary; then escalate to [security-audit-review](../security-audit-review/SKILL.md) rather than widening the review.

### Checklist

1. **Boundaries.** List what enters the step's code and from whom: user content, operator input (env, CLI, ids, SQL), peer nodes (database responses, exports), database rows, files, network. For each, name the first function that touches it and the guard, if any.
2. **Validation and marshalling.** Charset, length, numeric range and casts, emptiness; parsers of bytes, text, and JSON; validation done with `assert!`, `expect`, or `unwrap` on inputs (a panic instead of an error).
3. **Injection.** Every query, identifier, header, path, or command built with `format!` or concatenation; identifier quoting that does not escape its closer; `LIKE` patterns; read paths with root rights.
4. **Poisoning and wedging.** Values stored once and replayed forever (log bodies, deletion lists, DDL); denylists where an allowlist is needed; one input that can occupy a sequence number, a queue, or a retry loop without end; classification of behaviour by matching text that data can influence.
5. **Exhaustion and authority.** Reads and batches bounded by count but not bytes; temp files and response bodies without caps; default credentials and plaintext transport off loopback; control-plane writes and destructive operations that skip the lease fence.

Report each finding with a source, a sink, and the control that should have held. Escalate the rest.

---

## Role 3: Senior developer (performance, concurrency, async)

Goal: read every related file line by line and find wasted CPU cycles, excess memory/allocations, lock contention, concurrency races, and blocking/serial waits where work can proceed asynchronously or in parallel.

### Checklist

1. **Algorithmic complexity and hot paths.**
   - Quadratic loops (re-building/re-serialising growing batches per item, `O(N^2)` param scans, repeated hashing/sorting inside inner loops, linear scans of growing vectors/maps).
   - Redundant serialisation, cloning, and validation (serialising the same `Body`/params multiple times per send or resend; running full-string lowercasing twice per write; `String` allocations in tight loops).
   - N+1 queries and query storms (per-set Postgres queries on every broadcast notice, feedback loops where a write triggers a notice that re-runs the same pass, `CREATE TABLE IF NOT EXISTS` on every poll tick, opening a fresh `PgPool` per helper call).

2. **Memory footprint and streaming.**
   - Batch sizing bounded by count only when each item can be megabytes (should bound by bytes too).
   - Materialising whole backlogs, whole logs, or whole HTTP responses instead of streaming or paging one slice at a time.
   - Maps/caches that grow without eviction (metrics maps, lock maps, swept-position maps, node load maps).

3. **Locks, races, and shared connections.**
   - Holding a mutex or connection gate across network I/O, disk I/O, or slow bulk queries (head-of-line blocking live writes behind catch-up/maintenance reads).
   - Lock ordering across multiple mutexes/semaphores/Postgres row locks (deadlock freedom).
   - TOCTOU races between checking a condition (lease held, copy count > 1, node state) and mutating Postgres or SurrealDB under `READ COMMITTED`.
   - Unbounded task spawning vs. bounded concurrency (`JoinSet`, semaphores, single-flight per copy).

4. **Async discipline and non-blocking progress.**
   - Blocking std I/O (`TcpStream`, `fs::read`, `std::thread::sleep`) on async runtime threads instead of async I/O or `spawn_blocking`.
   - Inline awaits on slow/unbounded recovery work inside a latency-sensitive loop (e.g., awaiting a full snapshot inside the write reply loop, awaiting best-effort database drops on dead nodes inside the placement loop, serialising per-shard reads/writes that can run concurrently).
   - Polling in tight loops (e.g., fixed 20 ms sleep against `ECONNREFUSED`) where `Notify` or exponential backoff belongs.
   - Missing timeouts on dials, reads, and external calls; cancellation safety when futures are dropped inside `tokio::select!`.

---

## Severity rubric

Order issues strictly by severity, highest first.

| Severity | Prefix | Criteria |
| --- | --- | --- |
| **Critical** | `C1`, `C2`, … | Data loss, silent history fork/corruption, arbitrary code/query execution at a real boundary, or a stale holder destroying live data. |
| **High** | `H1`, `H2`, … | Cluster/wiki outage (writes or reads wedged), OOM crash under realistic load, severe availability break during the failure mode the step exists to handle, or blocking a documented deployment mode (e.g., TLS/multi-host). |
| **Medium** | `M1`, `M2`, … | Correctness gap on an uncommon or race path, security/hardening gap at an internal or future boundary, bounded resource leak or performance bottleneck on large inputs, or a stranded copy that requires restart/takeover to heal. |
| **Low** | `L1`, `L2`, … | Minor inefficiency, noisy/imprecise logging, config parsing edge case, missing test coverage, doc mismatch, or harmless race with safe fallback. |

When an issue only triggers under a precondition that is not active in dev (larger data, multi-host, a later board's caller, concurrent operators), mark **When:** `Latent (<precondition>)` and calibrate severity to its impact once that precondition holds.

---

## Decision rubric

Create a decision (`D1`, `D2`, …) **only** when all three are true:
1. More than one reasonable fix exists with meaningfully different trade-offs.
2. Neither the design doc nor an earlier review has already settled it.
3. The choice changes a documented rule, an operator-visible behavior, a public API/schema, or the safety-vs.-availability trade-off.

Do **not** create a decision for an unambiguous bug fix (e.g., an obvious bounds check, fixing a quadratic loop, or adding a missing fence check already required by the spec).

Every decision must contain:
- **In one sentence:** the concrete choice being made.
- **Surrounding context & data flow:** what exists today, which mechanisms interact, and why the gap occurs (include a Mermaid `sequenceDiagram` or `flowchart` whenever two or more components/processes interact, showing today's flow vs. the recommended flow).
- **Options:** recommended option first in bold, then alternatives, with concrete pros/cons for each.
- **Impact:** effect on safety, availability, load, other issues, and what stays unchanged.

---

## House conventions

- **File naming:** place the review next to the reviewed plan/spec, named `<topic>-review.md` or `<topic>-issues.md` to match sibling files.
- **References:** cite files as relative markdown links and code by function/type name (not line numbers, which go stale).
- **Stable anchors:** headings use `## C1. <Title>`, `## H1. <Title>`, `### D1. <Title>` so GitHub-flavored markdown anchors (`#c1-...`, `#d1-...`) stay predictable; never repeat a `### Dn.` heading inside an issue body (link to the top-level decision instead).
- **Statuses:** `Open` → `Done` (or `Taken` for decisions; use `🟢 **Done**` / `🟢 **Taken**` when matching sibling files). Keep the `**Progress (<date>).**` line updated.
- **No speculation:** every listed issue must cite a verified code path. List what was rechecked and found clean in the intro so later audits do not redo it.
- **Resolve discipline:** record taken decisions in the review file *before* editing code; add a test that fails without the fix; record an `**Actual:**` paragraph on each resolved issue naming the changed functions and tests.

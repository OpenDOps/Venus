# Adaptive review reference: domain profile, universal role lenses, rubrics

Used by [SKILL.md](SKILL.md); the rule register, the decision gate, and criteria C1–C7 are in the shared modules [../review-core/rule-register.md](../review-core/rule-register.md) and [../review-core/decision-gate.md](../review-core/decision-gate.md); the review skeleton in [../review-core/templates/review-template.md](../review-core/templates/review-template.md). Every checklist here is **domain-agnostic** — derive concrete checks, extreme values, and edge-case tests by instantiating these principles against the **Domain Context Profile** built in Step 2.

---

## Domain Context Profile (built in Step 2)

Extract these six items from the reviewed document and source files before spawning role passes:

1. **System archetype(s):** e.g., distributed store, stateful worker/queue, API/RPC/streaming server, realtime sync engine, CLI/batch pipeline, parser/compiler, browser/UI client, agent/LLM orchestrator.
2. **Unit of work & scarce resources:**
   - Primary unit flowing through the system (e.g., request, record, document, message, job, frame, chunk).
   - Scarce resources (RAM, disk, file descriptors, connections, locks, CPU, external quotas/tokens, UI frame budget).
   - What accumulates over time without bound unless explicitly trimmed, evicted, or compacted.
3. **Trust boundaries & actors:** every input producer (untrusted user, operator/config/env, peer service, persisted storage, third-party API, filesystem/OS) and where its input enters the code.
4. **Dev-vs-production delta:** what holds in local tests (loopback addresses, small fixtures, single process/node, fast reliable links, clean shutdown, happy-path identifiers, privileged defaults) vs. real deployments.
5. **Stateful entities & configuration knobs:** every state machine (entities and their states), persistent metadata store, and tunable limit/timeout/threshold.
6. **Calling framework & call order:** every framework or runtime that calls the code under review (an HTTP server, a scheduler, a callback registry, a queue consumer, or any other runtime that owns the call order), the order of the steps it runs around each call, the locks it holds during them, and whether each call finishes before the next one starts. This item is the summary of `02-frameworks.json` ("Framework boundary" below); it is `none` when no framework calls the code.

### Event model (Step 2) — when order can change the result

Build this when the locus inventory shows shared state with two or more independent writers or wakers. A data-flow diagram of the normal order is not enough: that diagram is also what a race looks like on the happy path.

**Events.** One row per source. Two sources of the same kind of event are two rows.

```
| id | source | locus | late / duplicate / lost / reordered? | visible when | guaranteed ready at that moment |
| --- | --- | --- | --- | --- | --- |
| V1 | periodic poll | `pkg::poll` | duplicate, late | the poll returns | name the reads that are safe, and the reads that are not |
| V2 | push notification | `pkg::onPush` | lost on reconnect, reordered across workers | the handler runs | name the reads that are safe |
| V3 | framework step: the writer lock is taken before the flush | `store::flush` | never reordered: the framework runs it before V4 | the lock is held | no new write can run until V4 releases the lock |
| V4 | framework step: pending writes are replayed, then the lock is released | `store::replay` | never lost while the process lives | the lock is released | every pending write has been replayed |
```

**Framework steps.** Every step a calling framework runs around a call into the code is an event row, with the framework line that shows it (`02-frameworks.json`). For each pair of events, the model says whether the framework's locks and call order allow both orders; a pair the framework forbids is not a race the ordering pass has to check, and the row names the line that forbids it.

**Shared state.** One row per piece of state those events write, read, or wake. Include unchanged code the handlers call. When a persisted row has no version, generation, or writer tag, the writers cell names every binary that can write it. Different builds that share one store are two writers of that row. A later write that replaces the whole record counts, even when that binary is unchanged by the diff. For each writer, name the source that shows it runs, or has run, against a store the reviewed code reads.

```
| id | state | writers | readers | wakers | retry after a failed handler |
| --- | --- | --- | --- | --- | --- |
| T1 | shared cursor | V1, V2 | worker, feed | V1, V2 | name the event that retries, or "none" |
```

**Stored-record versions.** For each stored record whose format the change alters, one row: the builds that can read or write it at the same time, and whether its table, key, or namespace separates them by version. The storage version follows the record format, not the release name.

```
| record | format change | builds that share the store | versions the reader accepts | separated by format? |
| --- | --- | --- | --- | --- |
| W1 order row | new field | every release | any | no — one table, no version check |
| W2 profile row | new field | every release | only its own name | no — another build with that name stores the old format |
| W3 index row | new field | every release | — | yes — new table, written only by builds with the new field |
```

A matching version name does not separate formats: two builds can share the name and store different formats. Write `yes` only when every row the reader accepts was written in the new format. Read this in `02-stored-builds.md`, which `stored-writers.py builds` writes from the published builds ([../review-core/oracle.md](../review-core/oracle.md) §2a).

**Diagram.** One diagram per shared state with two or more writers or wakers, showing both sources and the reads the handlers make. The diagram is an index into the tables, not a substitute for the event × state grid.

When no such state exists, write one line: `event model: none — no shared state has two independent writers or wakers`. The stored-record versions table is still written when the change alters a stored record's format.

### Framework boundary (Step 2) — who calls the code, and in what order

A framework that calls the code under review decides which sequences of calls production can produce: its locks, the order of its steps, the checks before each call, and whether a call returns before the next one starts. An experiment that drives the code without it tests sequences production never makes, so Step 4c runs those experiments through the framework ([../review-core/oracle.md](../review-core/oracle.md) §2b). Step 2 writes `02-frameworks.json` from the pinned framework source in the module cache or vendored tree, found through the module file (`go.mod`, its `replace` lines, `Cargo.lock`, `package-lock.json`), never from memory or the framework's documentation alone.

One entry per framework that calls a locus of the inventory:

- `name`: the short name experiments cite.
- `module`: the module and the pinned version, after any replace.
- `source`: the absolute path of that source on this machine.
- `entry`: the interface the framework calls and the function behind it.
- `loci`: every `file::function` of the code under review that is reached only through this framework.
- `steps`: the framework's call order around the entry, each with `step` and `at` (an absolute `path:line` or `path::symbol`): the locks it takes and releases, the calls before and after, retries, timeouts, and whether each call runs inline or on another goroutine or thread.
- `production`: every option that changes that order or its checks, with the value production uses, read from the node's start code and its default configuration: pool sizes, recheck switches, timeouts, hooks, the client wired in.
- `harness`: how a test builds the real framework object with those settings, naming the repository's test helper when one exists.

```json
{"frameworks": [{"name": "worker", "module": "github.com/example/runtime@v1.4.2", "source": "/home/me/go/pkg/mod/github.com/example/runtime@v1.4.2",
  "entry": "Worker.Run and Worker.replay call the app's Handle through the in-process client",
  "loci": ["app/handler.go::admit"],
  "steps": [{"step": "Flush takes the writer lock before the app flush", "at": "/home/me/go/pkg/mod/github.com/example/runtime@v1.4.2/store/flush.go:460"},
            {"step": "Replay runs every pending write inline, then releases the lock", "at": "/home/me/go/pkg/mod/github.com/example/runtime@v1.4.2/store/replay.go::replay"}],
  "production": {"Replay": "true", "Size": "5000", "Admit": "size check"},
  "harness": "newTestWorker in app/worker_test.go builds the worker on the in-process client"}]}
```

When no framework calls the code under review, write `{"why": "<reason>", "frameworks": []}`.

`02-context.md` carries a summary table of the same rows, so a reader of the context sees the framework without opening the JSON; the JSON stays the full record:

```
| framework | module | entry | call order (locks held) | production settings | harness |
| --- | --- | --- | --- | --- | --- |
| worker | github.com/example/runtime@v1.4.2 | Worker.Run → app Handle | flush takes the write lock → app flush → replay every pending write inline → release | Replay true, Size 5000, admit size check | newTestWorker |
```

Step 2 ends with `experiment-check.py <workdir> check --frameworks-only --code <reviewed code>` and `locus-pairs.py <workdir> check`, which exit 0 only when the JSON is valid and every later pair after a shared helper is on the multi-locus rule list. A role agent that rules out an order or a state from a framework row opens the cited framework line first.


### Rule register (Step 1) — what the documents promise

Every normative statement of the shipped scope becomes one register row with a stable id (`R1`, `R2`, …), an authority level (design > subplan > plan > readme), its source anchor, and a kind (`rule`, `invariant`, `do-not`, `table-row`, `default`, `interface`, `ownership`, `acceptance`, `gate`, `exit`). Build it from every design, subplan, plan, and README the project has, following the target's links; a missing level is recorded, never invented, and the minimum is the design document. Steps 2–5 cite these ids: the Coverage map, the `CHECKED` grid's conformance rows, each finding's **Where**, and the Decision × rule matrix. Format and example: [../review-core/rule-register.md](../review-core/rule-register.md).

### Locus inventory (Step 2) — where a checklist item can land

The coverage grid (below) is `checklist item × locus`. Build the locus list from the profile and the code map, as `file::function` rows, one per:

- **Entry points:** public functions, API/RPC handlers, CLI commands, env/config parsing, job/queue consumers, timers and background tasks. Two sources of the same kind of event are two rows. An entry point a framework calls is marked with the framework's name from `02-frameworks.json`.
- **Writers of shared state:** every function that sets a shared flag, context key, or store key. Two writers of the same flag are two rows, even when one reader checks the flag.
- **Persisted data:** every table/collection/key, every record field that a peer, user, or operator can influence, every schema/migration.
- **Configuration knobs:** every env var, flag, constant limit, timeout, threshold, retry count.
- **Reply parsing sites:** every place a peer/network/file reply is decoded — including **error-text classification** (`contains("…")`, substring matchers, `Display`/text parsers) and custom binary/text decoders.
- **Rule implementations:** every function that decides a register rule — a predicate, normaliser, classifier, rewrite, bound — and every constant that states one; so a second implementation is a visible row, and the register's `code locus` column can list every site with its `delegates` / `independent` tag. The kind cell of each such row names `delegates → <helper>` or `independent`, and `then <symbol>` when the body calls a helper and then another function.
- **State transitions:** every transition of every stateful entity (who writes it, under what guard).
- **Concurrency loci:** every lock/mutex/semaphore, every serialized connection, every spawned task, every `await` that crosses an I/O boundary.
- **External I/O:** every outbound call (network, disk, database, subprocess), with its timeout/deadline status.

A 15k-line target normally yields 100–300 rows. Completeness matters more than brevity: a locus missing from this list is a locus no role will be asked about.

### Coverage grid (Step 3) — `CHECKED` table

Each role agent fills one row per **(its checklist items) × (applicable loci)**:

```
| checklist item | locus (file::function) | verdict | note |
| --- | --- | --- | --- |
| Architect / spec conformance / R7 | store.rs::load_set | finding → M8 | code breaks R7 (ack unbounded) |
| Architect / rule locality / R12 | engine::scanChunk, filters::assembleSSEBody | finding → L3 | both independent of sseclass::OpensAsJSONObject; diverge on "\n{…}" (space+tab trim vs JSON whitespace); no pin |
| Security / numeric extremes | store.rs::load_set (ack) | finding → M8 | ack = 0 acks nothing |
| Security / numeric extremes | writer.rs::fence_read_set (peer fence) | clean | raise_fence bounded (or: finding → H5) |
| Security / numeric extremes | api.rs::admit | measure → security-5 | counted items vs bytes the consumer reads; byte delta not yet measured |
| Architect / cardinality | router.rs::pick_pair | finding → H4 | pair truncated to 2 of 3 |
| Architect / lifecycle & signals | main.rs::main | finding → H7 | only ctrl_c |
| Performance / locks | link.rs::Conn::gate | finding → M9 | serialises all requests |
```

Verdicts: `clean`, `finding → <id>`, `accepted → <id>` (a justified copy whose drift is caught; the note names the barrier), `measure → <experiment>` (the check depends on a measurement Step 4c still owes), or `n/a (why)`. **`clean` means the check found nothing left over.** The note states what was checked. A note that admits a shortfall, a missing test, or something unmeasured (`residual`, `no dedicated` test, `untested`, `not measured`) is `finding → <id>` or `measure → <experiment>`. Whole-system items (dev-vs-prod axes) are instantiated **per locus class**, not once in prose. **Rule locality** is instantiated **per multi-locus rule** — one row for every rule whose `code locus` column has two or more entries, keyed by its id (or `unregistered:<name>` for duplicated logic the documents never registered), the locus cell listing every site — never per locus pair; a rule with a single site needs no row. **A role artifact with blank rows — or fewer rows than applicable loci × items — is `status: partial`** and the parent re-prompts only the blank rows.

Each proposed experiment is numbered in its role file. Its id is `<role>-<n>` (`security-5`). Step 4 writes one outcome per id in `04-experiments.md`: `Confirmed`, `Disproved`, `Blocked`, or `not run (<reason>)`.

The ordering pass fills a different grid, one row per **event × reachable state**:

```
| event | state | verdict | note |
| --- | --- | --- | --- |
| V1 poll reports N | cursor N-1, data for N not ready | finding → O1 | handler reads data that is not ready |
| V2 notification N | cursor N, N not processed | finding → O1 | retry swallowed because the cursor did not change |
| V2 notification N | cursor N, N processed | handled | duplicate is a no-op |
```

Verdicts: `handled`, `ignored (recovered by <event>)`, `unreachable (why)`, or `finding → <id>`. `atomic`, `CAS`, `mutex`, and `single writer` are not verdicts. An `ignored` row names the later event that recovers the work. A grid with fewer rows than events × reachable states is `status: partial`.

---

## Role 1: Architect

Goal: verify the design, state machines, ownership, resource physics, and deployment realism against the document and Domain Context Profile.

### Universal checklist

1. **Spec conformance and cross-feature contradictions.**
   - Every documented requirement, invariant, and Do-not rule (a register id) maps to an enforced code path, not a comment or caller convention; a finding names the ids it breaks.
   - Rules from different subsystems or earlier steps still hold when running concurrently (e.g., background maintenance vs. foreground traffic, recovery vs. normal mutations, retries vs. idempotency).
   - Flag silent doc/code drift where implementation quietly takes a cheaper or narrower path than promised.

2. **Rule locality and reuse (one rule, one implementation).**
   - Walk the register's `code locus` column and the Rule-implementation rows of the locus inventory — `02-context.md`'s multi-locus rule list is the input, handed over as fact. For every rule with two or more sites, verify each tag: `delegates → <locus>` (its body calls the one implementation, or both call a third — forwarding wrappers are this, and are not a finding; several callers of the same function are several delegates) or `independent` (its body carries the rule's own comparison, trim, literal, rewrite, or bound — identical text counts as independent, and two named constants with one value and one meaning, a sampler universe and its validator bound, are two independent sites). A caller that drops the error the implementation returns is a correctness finding about that caller. Two sites that share a helper and then classify, compare, or rewrite on their own are two `independent` sites of that later rule: `delegates → unwrap` does not cover the classify wrappers around it. The multi-locus list is the starting input. Also walk the Rule-implementation rows. When two of those rows share a helper and then classify on their own, and the list omitted that pair, write the missing `unregistered:<name>` row and raise the reuse finding. A `clean` verdict on the shared helper does not close the later pair.
   - An `independent` pair is a finding **unless** something keeps the copies apart: a layer or import rule (which binary may link which package — check it with the project's dependency tool and its guard tests, never from memory, and cite it), a build tag, a dependency direction, a performance reason a measurement names. The reuse check below decides the status.
   - **The reuse check.** It applies only to sites tagged `independent`. Ask in this order and stop at the first answer that settles it:
     1. **Do the copies differ on some input?** Then it is a correctness finding and stays `Open`, unless the design records the difference (`Accepted`, with the anchor).
     2. **What keeps them apart?** Name the symbol, whether it is exported, whether the import is allowed, and the source line that shows it. The dependency tool answers the import question only; read the declaration for the other. "Sharing would import internals" with no source line is not an answer. When nothing keeps them apart, the finding goes on with sharing the code as its fix; Step 4d closes it when a test already fails on a change in either copy. An encoder and its decoder, or a write and its read, are not two copies of one rule.
     3. **Is drift caught?** Name the test and which copy each test runs. A test of our copy alone does not notice a change in a dependency's copy; a test that runs both and compares them does. When a change in either copy would fail a test, the copy is `Accepted`. Otherwise it stays `Open`, and its fix is the missing test.
   - The answers go on one line of the issue, which `review_issues.py` checks against the status:

     `**Barrier.** Copies differ: no. Keeps them apart: `<symbol>` is unexported, import allowed; source `<file>::<symbol>`. Drift caught: yes, `<TestA>` (our copy, by mutation), `<TestB>` (runs both).`

     With no barrier: `Keeps them apart: none.` `Drift caught:` is `yes`, `no` or `blocked (<why>)`. An `Accepted` copy is not dropped and not raised again on `recheck` while its barrier and tests stand.
   - Say which kind of finding it is. **Copies agree** on every input you tried: a style finding, `Latent (next edit to either copy)`. **Copies diverge** on a named input class: a correctness finding at the severity of its effect — run the Security lens's degenerate-input corpus through both (whitespace variants, empty, prefix collision, case, unicode) and name the input, the two results, and what the difference reaches (a value two parties compare to agree is High or Critical).
   - Name the **pin** — the test that feeds both sites the same inputs and would fail if one copy changed — or say there is none, and propose the mutation a pin experiment applies (invert the predicate, drop one byte from the trim set, move the bound by one). Step 4c runs it in the mutation worktree, never in the checkout.
   - **Drift:** a rule the documents say changed (a dated amendment, a plan step) shows the change at every site; a site left on the previous behaviour is a finding at any count.
   - Duplicated logic that no register row names (a normaliser, a bareword rewrite, a parser) is still a finding: record it under `unregistered:<name>` and propose the register row it deserves (`rule` or `invariant`), so the fix and its one-definition rule land together.

3. **State machines, crash points, and ownership.**
   - Enumerate every state and transition of every stateful entity from the Domain Context Profile.
   - Hunt for **dead states** (entered on a partial failure with no retry, timeout, or owner to move it out), **split states** (in-memory state disagreeing with persisted state), and **missing authority checks** (a stale or non-owning instance mutating shared state).
   - Trace crash/restart/abort between every pair of sequential steps `k` and `k+1`: what is left on disk, in shared metadata, and in flight?
   - When a framework calls the code, take the steps from its call order (`02-frameworks.json`): a crash between two of the framework's steps, or a restart that starts the framework's state empty while persisted state survives, is a pair to trace.
   - Check freshness and monotonicity of one multi-step operation, and partial-failure semantics of that operation. Event order across independent sources, readiness of the data an event implies, and lost wakes belong to the Ordering role.

4. **End-to-End Resource & Amplification Accounting.**
   - Pick the **unit of work** from the Domain Context Profile and trace one unit from entry to exit across memory, network/IPC, storage, fan-out, and retention/cleanup.
   - Count **amplification factors**: how many times the unit is copied, serialized, written, or sent. Check whether alerts, caps, and batch sizes measure the **actual scarce resource** (e.g., bytes or latency) rather than an unreliable proxy (e.g., item count).
   - Trace **three scales**:
     - **Zero / empty:** empty input, zero peers/workers, brand-new or wiped state.
     - **Single outlier (`10–100×` normal unit size):** what happens when one unit exceeds a chunk limit, timeout, or memory budget? Does it fail cleanly or wedge all subsequent work?
     - **Sustained scale (`1000×` volume / backlog / history):** what breaks once logs, queues, caches, or entity counts grow for weeks or months?

5. **Dev-vs-Production Delta Audit.**
   Walk the profile's dev-vs-prod delta across six universal axes:
   - **Addressing & transport:** local literals vs. hostnames/DNS, IPv4 vs. IPv6, plaintext vs. TLS/mTLS, proxies/NAT.
   - **Resource caps & storage:** container memory/CPU/FD limits, ephemeral/tmpfs scratch dirs vs. persistent volumes, disk full.
   - **Identity & least privilege:** dev default credentials, shared/colliding instance IDs, overly broad permissions on read-only paths.
   - **Lifecycle & signals:** startup ordering when dependencies are degraded, graceful shutdown signals (`SIGTERM` vs. `SIGINT`), rolling upgrades/version skew, failover symmetry. Instantiate on every long-lived process entry point and every lease/lock holder: what releases it on each exit path? Different builds that share one store are a production condition: another build writing a row the reviewed build later reads is in scope, even when a single-build test never runs that writer. Whether that writer is reachable follows the reachable stored value rule.
   - **Cardinality & ordering:** `1` vs. `N` instances/tenants/partitions, lexicographic vs. numeric ID sorting (`"10" < "2"`), fan-out cost at max configured cardinality, **and every "pick k of N" / "first N" / truncation site when N grows past k** (a pair chosen from 3 copies, a `LIMIT`, a top-k) — is the surplus ever consulted, or is it silently dropped?
   - **Imperfect networks & peers:** hung/black-holed peers (no reset), truncated streams/EOF mid-transfer, clock skew, partitions.

6. **Test coverage audit (final batch, after production findings are written).**
   - Map each documented scenario or invariant to its test. Flag rules with no test, tests that only assert metadata rather than actual outcomes, timing-dependent tests (fixed sleeps, wall-clock races), and any test-only bypass helpers reachable from production builds.
   - Each untested cell of the Coverage map is a Low `test` finding, unless a defect's **Test** line already requires that case. A coverage gap is not closed as "no separate finding". A coverage-map gap stays its own Low `test` finding when a nearby reuse or start finding’s **Test** line asks for a different case. A pin of a copied start body does not cover the flag gate that chooses that body. A test that calls only the helper under the gate leaves the gate untested.
   - A test covers a rule only when it uses the production decoder, the production entry the caller uses, and the input class or resource the rule names. A timeout, classify, or parse test that feeds labels, a fake decoder, or a stand-in message does not cover the production encoding and authentication path. A test of another input class does not cover the named class either. The Coverage map Gaps cell names the missing class.

---

## Role 2: Security lens (short form)

Goal: find security, input-validation, marshalling, and state-wedging flaws across every trust boundary in the Domain Context Profile. **Read production code only:** rely on `02-context.md`'s enriched Coverage map to see which boundary inputs are untested, and inspect a specific test function via narrow lookup only when checking a concrete hypothesis or test-only bypass. (This is the step/design review lens; the full multi-phase attack-class audit lives in `security-audit-review/reference.md`. Escalate there when this lens turns up more than a couple of findings or the target changes a trust boundary.)

### Universal checklist

1. **Boundary inventory.** For every actor/boundary in the Domain Context Profile (end user, operator/config/env, peer service, persisted metadata, files, network), name the entry function and the guard (if any). When a framework calls the entry function, a check the framework runs before every call counts as a guard, and the row cites the framework line; a check the framework runs only for some callers does not.
2. **Degenerate-Input Matrix.** For each boundary and configuration knob, systematically probe five universal classes:
   - **Numeric extremes:** `0`, negative, integer overflow, narrowing/truncating casts, `MAX`, division/modulo by zero.
   - **Size & shape extremes:** empty, missing/null, duplicate keys/IDs, single oversized payload, deeply nested structures, unbounded collections.
   - **Sink syntax & delimiters:** characters meaningful to any downstream interpreter, query language, header format, glob/pattern matcher, shell, or path resolver (quotes, escapes, closers, wildcards, control chars, CRLF, path separators, invalid UTF-8). **Include whitespace/comments inside tokens** (`rand ::` vs `rand::`, `time  ::  now`) when a denylist matches literal substrings, and alternate spellings/case/Unicode look-alikes.
   - **Failure handling & unmarshalling:** panics/assertions on external input; silent fallbacks to `0`/empty/`Ok` when parsing fails; custom parsers with missing escape or EOF checks; classifying errors or control flow by matching substrings inside untrusted/echoed text; **status-code checks that match a prefix (`HTTP`, `200 OK`) rather than the code**.
   - **State-machine traps & poisoning:** values persisted once and replayed/retried indefinitely (logs, queues, schemas, metadata); denylists where an allowlist is required; one bad input that wedges a shared queue, sequence number, lock, or crash-restart loop; **a single unit that exceeds a size/cap limit — is it refused, or emitted alone and allowed to stall the pipeline?**
   - **Numeric extremes on peer-supplied values:** apply `0`, negative, `MAX`, overflow-on-increment not only to config/map rows but to **every number a peer reports** (positions, fences, counters, lengths) — can one peer push a monotonic value to its ceiling and brick the mechanism?
   - **Paired copies:** for every rule the register lists with two or more sites (`02-context.md`), run this matrix through **each** copy and report the input class where they diverge — the lenient copy is the one an attacker reaches. A divergence is a correctness finding at the severity of what it reaches, whatever the Architect says about the copies agreeing elsewhere. When the copies classify messages, feed a wrapped message through both wrappers, not only through the shared unwrap helper.
3. **Authority, isolation & exhaustion.**
   - Least privilege on read/probe paths vs. write/admin paths; missing ownership/fencing checks on control-plane or destructive operations; TOCTOU between check and act.
   - Unbounded reads/responses into memory, predictable temp paths (symlink/clobbering), missing overall deadlines on streaming I/O, secrets or sensitive payloads written to logs/errors.

Report each finding with source, sink, broken control, and whether it should escalate to `security-audit-review`.

---

## Role 3: Senior developer (performance, concurrency, async)

Goal: read every related file end-to-end and find wasted cycles, avoidable memory/allocations, lock contention, memory races, and blocking/serial waits where work can proceed concurrently or off the hot path. Event order and lost wakes belong to the Ordering role.

### Universal checklist

1. **Algorithmic complexity and hot paths.**
   - Quadratic or super-linear loops (rebuilding/re-serializing growing batches per item, nested scans, repeated hashing/sorting inside loops).
   - Redundant serialization, cloning, formatting, or full-payload validation on hot paths and retry paths.
   - A **specialisation copy** beside the general implementation of a rule (a hand-rolled fast path for the same decision) is a reuse finding unless a benchmark, a comment, or a README names the reason and a test pins it to the general path; propose the measurement when the reason is claimed but not shown.
   - **Reply amplification:** does each write's reply echo the written payload (framework default `RETURN`/echo semantics), and is each reply then rendered to text, lowercased, or re-parsed only to extract a status? Measure it when unsure (propose an experiment).
   - Query/RPC amplification: N+1 calls, broadcast storms triggered by routine cache/heartbeat/position updates (statement-level triggers/notifications on tables whose non-key columns change constantly), feedback loops where an action triggers its own re-run, DDL or connection-pool creation inside hot loops.

2. **Memory footprint, streaming & eviction.**
   - Batches or pages bounded by count without a byte bound; materializing whole backlogs, histories, or responses when streaming/paging is possible.
   - Unbounded in-memory queues, caches, or maps keyed by dynamic IDs with no eviction or cap.
   - Client-side filtering of large payloads that could be projected or pre-filtered before fetching full bodies.

3. **Locks, races & shared channels.**
   - Holding a mutex, semaphore, or serialized connection gate across network I/O, disk I/O, or slow bulk operations (head-of-line blocking unrelated work).
   - Lock ordering across multiple locks/resources (deadlock risk); TOCTOU races under concurrent writers or default database isolation levels.
   - Locks the calling framework already holds when it calls the code (`02-frameworks.json`): a call from inside that callback that takes the same lock again, or waits for a lock whose holder waits for the callback, deadlocks. Check every lock and blocking call the code makes from such a callback against the framework's lock order.
   - Missing single-flight deduplication on cache misses/reconnects (thundering herds) and missing negative caching on failing endpoints.

4. **Async discipline & non-blocking progress.**
   - Blocking I/O, filesystem reads, or thread sleeps on async runtime threads; serial awaits inside loops where bounded concurrency belongs.
   - Slow recovery/cleanup work awaited inline inside a latency-sensitive request/reply loop instead of spawned with bounded concurrency.
   - Tight polling loops where event notification or exponential backoff belongs; missing connect/request/overall deadlines; detached background tasks not aborted on timeout/cancellation.

---

## Role 4: Ordering (event order, readiness, lost wakes)

Goal: find handlers that assume one arrival order, that run before the data they read is ready, or that fail and are never retried because the retry event looks like a duplicate. Runs only when Step 2 recorded an event model. **Read production code only**, plus a targeted test lookup when a test encodes an order the code must not assume.

The check is bounded: every pair of events in both orders, plus one handler failure. Do not enumerate every interleaving of three or more events.

### Universal checklist

1. **Both orders.** For every pair of events that touch the same shared state, what happens in A then B, and in B then A? A path that is correct only in the documented order is a finding. When a framework calls the code, ask first whether its locks and call order allow the second order; an order the framework forbids is `unreachable`, with the framework line that forbids it, and an order it allows is checked in both directions.
2. **Delivery faults.** What if an event is duplicated, lost, late, or reordered? What if it arrives during startup, catch-up, or reconnect?
3. **Readiness.** When the event becomes visible, is every read its handler makes guaranteed to succeed? A height, cursor, or version that moves before the data behind it is ready is a finding, even if a later event would have made the read succeed.
4. **Retry.** If the handler fails, which specific later event retries it? A "nothing changed" check that swallows that event is a finding. "The next poll" is not a retry unless the poll actually wakes the handler.
5. **Monotonicity.** Can a late or reordered event move the state backwards?
6. **Same field, two meanings.** Do two sources write one field while meaning different things (saved vs applied, received vs committed, requested vs durable)?

Report each finding with the two orders, the state at each step, the read that fails or the retry that is lost, and a proving test that forces both orders.

---

## Cross-role failure-chain synthesis (Step 4b)

Performed by the parent after verifying every role report. Look specifically for links **between** roles:
- **Performance → Correctness:** a slow bulk op or lock hold triggers a timeout → cancellation/retry leaves partial work running → state machine reuses an ID or corrupts state.
- **Input/Security → Availability:** one degenerate or oversized input triggers a panic, infinite retry, or head-of-line queue block affecting unrelated tenants/work.
- **Rule locality → Input/Money path:** two implementations of one rule (Architect, rule locality) → a degenerate input they classify differently (Security, paired copies) → the lenient copy is the one on the signing or paying path, so a count two parties compare disagrees. The chain carries the fix (one implementation); the issue carries the severity (by effect).
- **Security/Parsing → Persistence:** an unchecked value or swallowed parse error lands in durable storage and poisons every subsequent replay, replica, or restart.
- **Deployment delta → Correctness/Availability:** a non-dev setting (DNS, TLS, signal, cardinality, container cap) breaks a control mechanism (probes, fencing, cleanup, fail-closed checks).
- **Ordering → Availability:** an event raises a cursor before the data is ready (Ordering) → the handler fails and the retry event is swallowed as a duplicate → progress waits for a later, unrelated event, or a stall counter trips on a healthy dependency.

---

## Edge-case verification discipline (Step 4c)

When a finding hinges on an edge case that can be tested locally without changing production code:
1. Pick the level from `02-frameworks.json` ([../review-core/oracle.md](../review-core/oracle.md) §2b): a **framework** test for a function a framework calls, which builds that framework with its production settings and enters through its public entry; a **unit** test (self-contained unit, parser, state-machine) for code no framework calls. A mock replaces external I/O, never the framework that calls the code. Both stay fast and deterministic, with no external infra.
2. Run the test and record the actual result in `## Verification experiments`:
   - **Confirmed:** reproduces the bug (record exact observed output/panic/assertion failure); the oracle and the scratch proof become the regression test during `resolve` ([../review-core/oracle.md](../review-core/oracle.md)). A `Confirmed` experiment keeps the finding only when its input is a value a production writer can persist, or a live input the process accepts. An experiment that alters a stored value, or that feeds a record the process would not accept as a live input, confirms the reader. Record that experiment. The finding then follows the reachable stored value rule. It also keeps the finding only at level `unit` or `framework`: a test that calls code a framework calls without that framework, skips one of its steps, runs outside the lock it holds, or installs a hook or option production does not set is a `reader` experiment, and the finding is `Overstated` unless a `framework` experiment or a cited reading of the framework shows production reaches the same state. The assertion keeps every precondition the finding states ([../review-core/oracle.md](../review-core/oracle.md) §3).
   - **Disproved:** code handles the edge case safely (remove the finding from `## Issues` and document why it held).
   - **Blocked:** requires unavailable live infra/hardware (keep the finding with `Latent` or exact precondition and record the ready-to-run test sketch; kind `blocked`). First read the code that would produce the precondition, a dependency's code included: the finding stays `Latent` only when that code shows the precondition can occur, and is `Overstated` when it shows it cannot; the row records `precondition: shown|ruled out <path>:<line>`.
3. Keep the scratch proof in `<workdir>/tests/<issue-id>/`. Do not write it into the checkout, so `review` mode leaves the source tree clean. `--keep-tests` keeps the mutation worktree; the scratch proofs stay either way.
4. Every proposal from Step 3 gets one of those outcomes, or `not run (<reason>)`, named by its id. `grid-check.py <workdir> check` exits 0 before Step 4 finishes.

**Ordering experiments.** An ordering finding is confirmed by a test whose fake source moves its stages separately: the event becomes visible, then the data the handler reads becomes ready. The test forces both orders and requires the same final state, and it delivers the retry event after a forced handler failure. A test that encodes only the happy order does not disprove the finding. When a framework calls the handler, the fake source is the framework itself: both orders are forced through its entry points from separate goroutines or tasks, the experiment cites the framework lock code that allows the interleaving, and an order the framework's locks forbid is not one of the two.

**Pin (mutation) experiments for reuse findings.** A reuse finding whose copies agree today claims they *can* drift; the experiment measures whether anything would notice. It **never runs in the checkout — not even as a temporary edit**: the review's contract is that the checkout is left exactly as found, and an edit-and-revert interrupted between the two halves would break it. [SKILL.md](SKILL.md) Step 4c therefore cuts a detached **mutation worktree** ([../review-core/scripts/mutation-worktree.py](../review-core/scripts/mutation-worktree.py)) at the checkout's `HEAD` plus its uncommitted changes, records its base and baseline next to it, and runs every mutation there, writing each step to `04-experiments.md` before it happens so an interrupted experiment resumes from disk:

- Choose one minimal mutation that produces exactly the drift the finding fears — invert a predicate, drop one byte from a trim set, move a bound by one, swap a literal — and the touched suites as the command.
The outcome is read together with the **Barrier** line, which is settled before the experiment:

- **No test fails → Confirmed (unpinned):** the finding stays `Open` and keeps its severity. With no barrier the fix shares the code and leaves a **pin test** behind — a table-driven corpus through the one implementation via every former call site. With a barrier the fix is that test alone, run through both copies.
- **A test fails → Disproved as a drift risk (pinned by that test):** record which test pins the copies and which copy it runs. With a barrier the finding is `Accepted` once both copies are covered; with none, Step 4d closes it as `Overstated (covered)` when a change in either copy fails a test, and keeps it otherwise.
- **Blocked** when the mutation would need a change outside the worktree (generated code, a vendored dependency, a toolchain); keep the sketch.
- The proving test of an unpinned reuse issue is that pin test: it passes before and after the fix, and its proof is that it fails under the recorded mutation and passes once the mutation is reverted — `implement-fixes` runs that check in the fix's own worktree.

---

## Severity rubric

| Severity | Prefix | Criteria |
| --- | --- | --- |
| **Critical** | `C1`, `C2`, … | Data loss, silent divergence/corruption, arbitrary query/code execution at a reachable boundary, or a stale/unauthorized actor destroying live data. |
| **High** | `H1`, `H2`, … | Service/tenant outage (writes or reads wedged), OOM crash under realistic load, major availability break during a designed failure mode, or blocking a documented deployment mode. |
| **Medium** | `M1`, `M2`, … | Correctness gap on a race or uncommon path, security/hardening gap at an internal or future boundary, bounded resource leak or scale bottleneck, or a stranded state requiring restart to heal. |
| **Low** | `L1`, `L2`, … | Minor inefficiency, noisy logging, config edge case, missing test coverage, doc drift, or harmless race with safe fallback. |

Mark **When:** `Live` (current defaults can produce the input) or `Latent (<exact precondition>)`. "Usually", "rare", and "the lists often match" do not make a shown production path Latent; frequency belongs in severity.

**Reach and fix cost, at verification.** A confirmed finding names the production callers and the tests that reach the code its fix changes. A production path, or a test path, keeps it eligible. Test hardening and test fixes stay eligible when a test reaches the code. When neither a production path nor a test reaches that code, the status is `Overstated` and the note names the callers and tests that were checked. When the finding depends on a stored value, Reach follows the reachable stored value rule in [../review-core/oracle.md](../review-core/oracle.md) §2a. A scratch test that changes that value does not make the finding reachable. The status follows that rule. The finding also names the new branches, state, locks, helpers and error paths the fix would add, against those already in the functions named in Where. For each lock the fix takes and each call it adds, it names the locks already held where the fix runs, by the code under review and by the framework that calls it; a fix that takes a lock its caller holds for writing, or calls an API the code cannot reach from there, cannot be built, and the finding names one that can or says none is known. A performance win is written only with a measurement. When the win is small and the complexity at least doubles, the status is `Overstated` and the note holds both counts. `Overstated` is finished, like `Accepted`: the issue stays in the review and is not implemented.

**Duplicated rule implementations (Kind `Reuse`) are placed by what pins the copies and whether they diverge — never by the fact of the copy alone:**

| What the rule-locality walk found | When | Severity | Proving test |
| --- | --- | --- | --- |
| Every site delegates to one implementation (forwarding wrappers and several callers of the same function included) | — | clean | — |
| Independent copies; one shared corpus runs the same inputs through each | Live, harmless today | Low — style | mutation: a test fails |
| Independent copies; nothing feeds both the same input | Latent (next edit to either copy) | Medium | mutation: no test fails |
| Independent copies that classify a named input differently | Live | the correctness severity of what the difference reaches — a value two parties compare to agree is High or Critical | the input, through both call sites |
| Divergence the design records as accepted (a cited document anchor) | — | `Accepted`, with the anchor; not re-raised on `recheck` | — |
| Independent copies with a barrier that a source line shows; a change in either copy fails a test | Latent (next edit to either copy) | Low, `Accepted`, with the **Barrier** line; not re-raised on `recheck` | mutation of our copy: a test fails; the other copy: a named test runs it |
| Independent copies with a barrier; drift in one of them fails no test | Latent (next edit to that copy) | Medium, `Open`; the fix is the missing test | mutation: no test fails |

The reviewer states which row is claimed. Rows 2 and 3 are for copies with no barrier. A copy reported as a misclassification without a diverging input is rewritten to the row its **Barrier** line leads to; a diverging input reported as style is promoted to row 4.

---

## Decision rubric

Create a decision (`D1`, `D2`, …) **only** when:
1. More than one reasonable fix exists with meaningfully different trade-offs.
2. The design docs and earlier reviews do not already settle it.
3. The choice changes a documented rule, operator-visible behavior, public API/format, or safety-vs-availability balance.

**"Why does this exist?" invariant check:** Before proposing to remove, bypass, or relax an existing lock, guard, serialization gate, check, or workaround, trace its comments, callers, and underlying library/protocol semantics to prove *what invariant it currently protects*. Never recommend removing a protective mechanism without proving the invariant still holds or specifying the replacement mechanism that preserves it. The same check before **merging two implementations of a rule**: prove what keeps the copies apart — a layer or import rule (checked with the dependency tool and the guard tests), a build tag, a dependency direction, a measured performance reason — and recommend only the merge those rules allow. A merge that needs a new edge between packages the design keeps apart moves the layers, which is `needs-human (C6)` however clear the choice looks; one the design already assigns to the shared package is `auto-takeable`.

Every decision includes: **In one sentence**, **Surrounding context & data flow** (with a Mermaid diagram when ≥ 2 components/actors interact, plus how the recommended option changes it), **Options** (recommended first, in bold), **Impact**, and — from the decision gate in Step 5b — an **Auto-take verdict** (`auto-takeable` or `needs-human (Cn)`) with the register and experiment ids it rests on. A decision whose recommended option rewrites a level-1 rule, pre-empts another decision's option, or moves the architecture is `needs-human` however clear the choice looks.

---

## House conventions

- Place the review next to the reviewed document (`<topic>-review.md` or `--out`).
- **Intermediate artifacts:** every step writes markdown to one work directory (`<review-dir>/.review-work/<review-stem>/`, or `--workdir`); `00-run.md` holds the status ledger; steps 4 and 5 read only the artifacts, never conversation memory, so an interrupted run resumes from disk with `resume <workdir>`. Each artifact starts with `step`, `role`, `status: complete|partial`, `date`, `inputs`.
- Reference code by relative file link and function/type name (never line numbers).
- Every role pass runs as a subagent named after its role — `review architect`, `review security`, `review performance`, `review ordering` — as the Agent tool's `description`, never its `name` parameter or `isolation`; a gap re-prompt, stall continuation, or sharded pass is `review <role> #<n>` ([../review-core/README.md](../review-core/README.md), Subagent names; [../review-core/subagent-watch.md](../review-core/subagent-watch.md)).
- Use stable GitHub-compatible anchors (`## C1. <Title>`, `### D1. <Title>`); never duplicate `### Dn.` headings inside issue bodies — link to the top-level decision.
- Verify all internal and cross-file markdown anchors resolve cleanly before finishing.
- Never speculate: every kept issue cites a verified code path (and, where tested in Step 4c, an empirical outcome).

---

## Library-fact probes (reading cannot find these)

Some findings depend on a framework, SDK, or protocol **default**, not on the code's own logic. A pure read never produces them; a probe does. When a locus touches a library boundary, the role agent records the question as a **proposed edge-case experiment** (Step 3) even if it cannot answer it, and Step 4c measures it:

- **Transport caps and defaults:** max inbound/outbound message size, frame limits, connect/request/idle timeouts (and whether a configured `query_timeout` even applies to the engine in use), default retry/reconnect behaviour.
- **Default reply shapes:** what a write returns by default (echoed record vs. `NONE`), what a transaction returns per statement, how errors are surfaced (per statement vs. whole request) — relevant to reply parsing and to any text classification of errors.
- **Session/connection state:** which statements mutate per-connection state (`USE`/session variables) and therefore serialise or race across multiplexed requests.
- **Persistence-engine limits:** transaction size caps, memory thresholds that switch the engine into a degraded mode, disk-full behaviour, delete-by-range cost per row.
- **Concurrency primitives:** whether a `Notified`/`Watcher`-style primitive requires `enable()` before awaiting to not miss a notification; whether a timeout aborts or detaches the inner future.
- **Visibility versus readiness:** when a status, height, cursor, or version becomes visible, which dependent reads are already safe, and which become safe only after a later step (apply, commit, fsync, index). Record the question as an experiment when the library or protocol docs are the only source.

Each probe is written so it can be run as a self-contained scratch test (`E<n>`), its result is recorded in `04-experiments.md` like any other experiment, and a confirmed probe's files stay in `tests/<issue-id>/`. A probe of a framework listed in `02-frameworks.json` builds it with the production settings recorded there and is level `framework`.

---

## `--known` re-verification table (Step 4a)

When `--known <file>` is given, the parent builds this table in `04-verification.md` — one row per title, re-verified in source, never promoted on faith:

```
| known title (from --known) | where it lives now | verdict | new / linked issue |
| --- | --- | --- | --- |
| Router caps failover to 2 of 3 copies | router.rs::pick_pair | reproduced | → H4 |
| Probe accepts HTTP 500 as healthy | layout.rs::probe | reproduced | → H1 (merged, flow step 6) |
| serve ignores SIGTERM | main.rs::main | already fixed | — |
| … | … | not reproducible (why) / untested (blocked) | — |
```

Verdicts: `reproduced`, `already fixed`, `not reproducible (why)`, `untested (blocked)`. A `--known` title marked `reproduced` must point at an issue in this review or at a linked sibling issue; a `not reproducible` or `untested` row is reported explicitly in Step 7 so nothing known is silently dropped.

# Search cluster audit: design, code, and security

> **Merged (2026-12-05).** This file's findings are merged into [scale-audit.md](./scale-audit.md), which is the record to work from. This file stays as the record of its own run; its old ids map to the merged ids through the [merged issue index](./scale-audit.md#merged-issue-index).


This audit re-reads the whole search cluster as one system (2026-12-04): the design in [scale.md](../scale.md) and [plan.md](./plan.md) steps 1–13, and every source file of [surrealastic](../../../../crates/surrealastic/src) and [venus-graph](../../../../crates/venus-graph/src). It looks for what the earlier reviews did not: design limits that show up only at scale, per-file performance problems, and inputs that are invalid, oversized, or wrongly marshalled (injection, poisoning, OOM). It was a static read; no live suite was re-run.

Findings already tracked in [steps-1-9-issues](./steps-1-9-issues.md), [recover-spec-review](./recover-spec-review.md), [monitor-issues](./monitor-issues.md), [third-node-issues](./third-node-issues.md), and [graph-copies-review](./graph-copies-review.md) are not repeated. Rechecked with no new finding: the guarded write script, the one-statement lease claim, `switch_copy_databases`, rendezvous scoring, router hedging and failover, the retention arithmetic and its pins, `_layout_rids` shrink semantics, the Postgres statements in [store.rs](../../../../crates/surrealastic/src/store.rs) (every data value is a bound parameter), and the record bounds in `journal.rs`.

Code is referenced by function name, because line numbers move. **Live** issues happen in the dev shape today. **Latent** issues need a deployment outside loopback, a larger wiki, or a caller that passes untrusted text.

**Progress (2026-12-04).** Open: H1–H5, M1–M12, L1–L10. No decision is needed for any item yet; D1–D2 below become decisions only if the proposed fix is not accepted as written.

**Superseded in part (2026-12-04).** A second pass over the same design with the `design-code-review` skill, three role passes run as separate agents, is [scale-audit-skilled](./scale-audit-skilled.md). It keeps every issue below open and adds 25 that this audit missed, among them one Critical (a rolled-back lsn is reissued while a copy may hold the first body). Read the skilled review first; this file remains the record of the first audit and the owner of the issues below. Two issues below are widened there: H3 (catch-up reads) becomes the socket-level [H4](./scale-audit-skilled.md#h4-one-gated-socket-per-node-serialises-every-wikis-writes-and-reads), and M11 (guard replies by substring) gains the replay sink [H2](./scale-audit-skilled.md#h2-a-body-read-from-a-peer-is-replayed-under-the-writers-fence-with-only-the-denylist).

| # | Severity | Issue | Kind | When | Status |
| --- | --- | --- | --- | --- | --- |
| [H1](#h1-node-probes-need-an-ip-literal-and-speak-plaintext) | High | Node probes need an IP literal and speak plaintext | Design | Latent (blocks TLS and multi-host) | Open |
| [H2](#h2-one-oversized-document-wedges-a-wikis-writes) | High | One oversized document wedges a wiki's writes | Robustness | Live | Open |
| [H3](#h3-catch-up-reads-a-whole-batch-of-bodies-through-the-live-socket) | High | Catch-up reads a whole batch of bodies through the live socket | Performance / OOM | Live | Open |
| [H4](#h4-the-graph-set-stores-every-item-body-four-times-per-commit-and-the-log-never-shrinks) | High | The graph set stores every item body four times per commit, and the log never shrinks | Scale | Live | Open |
| [H5](#h5-commit-chunking-is-quadratic-in-items-and-statements) | High | Commit chunking is quadratic in items and statements | Performance | Live | Open |
| [M1](#m1-snapshot-exports-are-spooled-to-a-predictable-temp-file-on-the-writer) | Medium | Snapshot exports are spooled to a predictable temp file on the writer | Scale / Security | Live | Open |
| [M2](#m2-reader-inputs-have-no-size-limits) | Medium | Reader inputs have no size limits | Security / DoS | Latent (needs a caller) | Open |
| [M3](#m3-every-connection-signs-in-as-surrealdb-root-and-reads-are-not-proved-read-only) | Medium | Every connection signs in as SurrealDB root, and reads are not proved read-only | Security | Live | Open |
| [M4](#m4-bad-inputs-panic-instead-of-failing-the-job) | Medium | Bad inputs panic instead of failing the job | Robustness | Latent (needs the extractor) | Open |
| [M5](#m5-operator-strings-reach-surrealql-as-identifiers-and-like-patterns-as-wildcards) | Medium | Operator strings reach SurrealQL as identifiers, and `LIKE` patterns as wildcards | Security / hardening | Latent (non-dev) | Open |
| [M6](#m6-the-body-rule-is-a-denylist-of-four-patterns) | Medium | The body rule is a denylist of four patterns | Security / hardening | Latent | Open |
| [M7](#m7-a-permanently-failing-job-retries-every-second-forever) | Medium | A permanently failing job retries every second forever | Robustness | Live | Open |
| [M8](#m8-a-shards-backlog-is-loaded-whole-before-anything-is-applied) | Medium | A shard's backlog is loaded whole before anything is applied | Performance / OOM | Latent (large backlog) | Open |
| [M9](#m9-the-in-memory-shard-queue-is-unbounded-during-a-search-outage) | Medium | The in-memory shard queue is unbounded during a search outage | Scale | Live | Open |
| [M10](#m10-rids-are-deleted-with-no-table-allowlist) | Medium | `rids` are deleted with no table allowlist | Security / poisoning | Live | Open |
| [M11](#m11-guard-replies-are-recognised-by-substring-in-arbitrary-server-text) | Medium | Guard replies are recognised by substring in arbitrary server text | Robustness | Live (rare) | Open |
| [M12](#m12-the-http-client-reads-responses-whole-and-has-no-response-size-cap) | Medium | The HTTP client reads responses whole and has no response size cap | Security / OOM | Latent (bad node) | Open |
| [L1](#l1-default-root-credentials-and-plaintext-transport) | Low | Default root credentials and plaintext transport | Security | Latent (non-dev) | Open |
| [L2](#l2-numeric-environment-values-wrap-silently) | Low | Numeric environment values wrap silently | Robustness | Latent (misconfiguration) | Open |
| [L3](#l3-error-classes-are-guessed-from-message-substrings) | Low | Error classes are guessed from message substrings | Robustness | Live | Open |
| [L4](#l4-serve-handles-only-ctrl-c) | Low | `serve` handles only Ctrl-C | Robustness | Live | Open |
| [L5](#l5-small-postgres-and-sql-inefficiencies) | Low | Small Postgres and SQL inefficiencies | Performance | Live | Open |
| [L6](#l6-every-entry-is-serialised-several-times-per-send) | Low | Every entry is serialised several times per send | Performance | Live | Open |
| [L7](#l7-journalrs-has-no-checksum-and-is-not-wired-in) | Low | `journal.rs` has no checksum and is not wired in | Design | Latent | Open |
| [L8](#l8-node-ids-sort-as-text) | Low | Node ids sort as text | Robustness | Latent (≥ 10 nodes) | Open |
| [L9](#l9-an-epoch-flip-opens-in_sync-copies-on-empty-databases) | Low | An epoch flip opens `in_sync` copies on empty databases | Robustness | Latent (all graph copies wiped) | Open |
| [L10](#l10-sql-text-and-node-responses-reach-the-log) | Low | SQL text and node responses reach the log | Security / info | Live | Open |

## Fix order

1. **H2** and **M7.** Both turn one bad document into a wiki-wide write outage. They are small: cap an item, cap `attempts`.
2. **H1.** Blocks every deployment that is not loopback with IP literals, which is every real one (TLS, several hosts).
3. **H3** and **M8.** Bound catch-up and backlog reads by bytes, and move bulk reads off the live socket.
4. **M4** and **M11.** Replace panics and substring classification with errors and a marker. Cheap, and both fail catastrophically today.
5. **H4** with **M9.** Measure bytes on the graph set, and bound what the writer holds in memory.
6. **M2**, **M3**, **M5**, **M6**, **M10**, **M1**, **M12**, **L1.** Hardening at the trust boundaries: reader inputs, least privilege, identifier validation, the body allowlist, the `rids` allowlist, temp files, response caps, credentials.
7. **H5**, **L2**–**L10.** Performance cleanups and small robustness fixes.

---

## H1. Node probes need an IP literal and speak plaintext

**Severity:** High. **Kind:** Design. **When:** Latent in dev; blocks the documented TLS and multi-host setup. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — protocol](../scale.md#protocol) ("TLS (`rustls`) when a node is on another host"), [scale.md — failure detection](../scale.md#failure-detection) (probe: `GET /health` plus one row). Code: `probe` and `node_ready` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `probe_node` in [monitor.rs](../../../../crates/surrealastic/src/monitor.rs).

**Flow.**

1. `repl_node.url` is `http://surreal-search-0:8000` (a service name, as it is inside a Compose network) or `https://10.0.0.5:8000` (TLS, as scale.md asks for another host).
2. `probe` strips the scheme and calls `addr.parse::<SocketAddr>()`. A host name is not a `SocketAddr`: it returns `false` without opening a socket. An `https` URL would be spoken to in plaintext even if it parsed.
3. `Inner::probe_urls` stores `false` for the node on every tick. `Inner::probe_set` then calls `mark_down` for each of its copies: `lagging` in memory and Postgres, no catch-up. The monitor's `probe_node` never reaches its WebSocket read, so the node is `suspect` after three ticks and `down` after `REPL_DOWN_MS`.
4. Writes stop (the node's copies are `lagging` or `down`), placement starts replacing them, and the replacements are probed the same way. Every node whose URL is not an IP literal is declared dead while its WebSocket connections work.

**Fix.**

1. Probe over the same stack the data path uses: a `GET /health` through `rustls` for `https`/`wss` URLs, with host-name resolution (`tokio::net::TcpStream::connect((host, port))`), or drop the TCP probe and use the one-row `_repl:state` read on the monitor's own connection as the probe.
2. Refuse a `repl_node.url` at `add_node`, `join_node`, and `seed_nodes` whose scheme is not one of `http`, `https`, `ws`, `wss`, and log which probe the URL will get.

**Trade-offs.** A TLS probe costs a handshake per tick per node (one connection can be kept, as the monitor already does for its read). None otherwise.

---

## H2. One oversized document wedges a wiki's writes

**Severity:** High. **Kind:** Robustness. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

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

---

## H3. Catch-up reads a whole batch of bodies through the live socket

**Severity:** High. **Kind:** Performance / OOM. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — catch-up](../scale.md#catch-up) ("at most `REPL_CATCHUP_BATCH` (500) entries per range read"), [scale.md — protocol](../scale.md#protocol) ("one connection per node per process, requests multiplexed"). Code: `LaneCopy::catch_up`, `report_lost`, `log_fences`, `read_commits`, and `entries_from_log` in [writer.rs](../../../../crates/surrealastic/src/writer.rs) and [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Conn` and `query_json` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Flow.**

1. A copy falls behind. Its catch-up reads `SELECT * FROM _repl_log:{from}..={from + 499}` from the source over `Cluster::conn`: the same cached WebSocket that carries live entries for every set this writer has on that node.
2. The batch is bounded by count only. Entries may be up to `REPL_ENTRY_BYTES` (4 MiB) each, so one read can be 2 GB of rows.
3. In the writer the batch is materialised several times before the first entry is sent: the SDK `Value`, a clone of it for `from_value`, the `serde_json::Value`, the `rows.clone()` in `entries_from_log`, the parsed `Body` per entry, and the `logged()` JSON bound again on each send.
4. Meanwhile `Conn.gate` (one mutex per node) is held for the whole read: live entries to every other set on that node wait behind it, time out after 8 s, and their copies go `lagging`, which starts more catch-ups.
5. `report_lost` (whole log with bodies) and `log_fences(1..=tip)` (whole log) sit on the same gate; both are already tracked as graph-copies H1 and M1.

**Fix.**

1. Page catch-up by bytes as well as count: stop a page at `min(REPL_CATCHUP_BATCH, REPL_CATCHUP_BYTES)` entries (a new default, 16 MiB), selected with `SELECT id, tag, body` and streamed.
2. Read `_repl_log` ranges on the maintenance connection (`maint_conns`), never on the live socket, so a bulk read cannot delay an entry.
3. Parse one entry at a time and drop the raw rows before the next page is read.

**Trade-offs.** A bytes bound means a page of large entries holds few of them; catch-up takes more round trips, each of them small.

---

## H4. The graph set stores every item body four times per commit, and the log never shrinks

**Severity:** High. **Kind:** Scale. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — item table](../scale.md#item-table), [scale.md — log retention](../scale.md#log-retention) ("A graph commit set is not trimmed before step 14"). Code: `push_item`, `push_manifest`, and `Layout::write` in [layout.rs](../../../../crates/surrealastic/src/layout.rs); `Mover::alert_log_size` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A job projects a document. `project` builds one search item whose `body` is the document's shard rows.
2. `push_item` binds that body once (`UPSERT _layout_item:{key} … body: $p`). `push_manifest` binds every item's body again into the `_layout_commit` row.
3. Both statements, with their bound parameters, are the commit entry's `Body`. The entry is written to `_repl_log` on the commit set (the statements and the parameters, so the body a second time) and then executed (the `_layout_item` row and the `_layout_commit` row: the body two more times).
4. `_layout_item` keeps the current version and `_layout_commit` is trimmed to the lowest shard cursor, but `_repl_log` on a graph set keeps every version of every document's search projection until step 14, at twice its size.
5. `alert_log_size` counts entries (`head − trimmed`) against `REPL_LOG_ALERT` (5M). A wiki with large documents fills the graph node's disk long before it has five million entries, and nothing measures bytes.

**Fix.**

1. Measure bytes, not entries: `REPL_LOG_ALERT_BYTES` on the writer, checked from `_repl_log` row sizes at retention time (one aggregate on the maintenance connection), and the alert on bytes or entries, whichever comes first.
2. Until step 14, write `_layout_commit` items without the `body` and let a refill or a replay take the body of each key from the `_repl_log` row of that commit (one read per commit, paged). That removes one of the four copies on disk and one in the log. If that is too slow, keep the body in `_layout_commit` and drop the `_layout_item` upsert's copy from the log by making `_layout_item` a projection of `_layout_commit` (a later design change; record it as D1 below if wanted).
3. Raise the graph node's share of the budget in the plan's capacity notes: the graph node holds graph rows plus four times the search projection's history, on the same 1 GB memory cap and 64 MB block cache as a search node.

**Trade-offs.** Option 2 trades a read per commit on refill for 25 % less disk and log. None for the alert.

### D1. Store each item body once on the commit set

Open only if H4 fix 2 is not accepted as written.

- **Keep `_layout_commit.items` as `(key, item, tag, rids, delete)` and read the body from the commit's `_repl_log` row (recommended).** The log already holds every version; the refill and the replay read one more row per commit.
- **Keep the body in both tables (today).** One less read on refill, 25 % more disk and a larger log.

---

## H5. Commit chunking is quadratic in items and statements

**Severity:** High. **Kind:** Performance. **When:** Live (seconds of CPU on a job of a few hundred real documents). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — write path](../scale.md#write-path) (packs within `REPL_ENTRY_DOCS` and `REPL_ENTRY_BYTES`). Code: `commit_chunks`, `chunk_fits`, `finish_chunk`, `push_manifest`, `push_item`, `Body::split_bytes`, `extract_statement`, and `contains_param` in [layout.rs](../../../../crates/surrealastic/src/layout.rs) and [body.rs](../../../../crates/surrealastic/src/body.rs).

**Flow.**

1. A job has 300 documents whose items are 20 KB each, over `REPL_ENTRY_BYTES`, so `commit_chunks` leaves its one-chunk fast path and walks the items.
2. For every item it calls `chunk_fits(&carry, &trial)`, which runs `finish_chunk(prefix.clone(), &trial)`: that clones the commit body, rebinds every item's `logged()` body in `push_item`, rebinds all of them again in `push_manifest`, and calls `byte_len`, which serialises every parameter. The cost of step `n` is proportional to the size of items 1..n.
3. With 256 items of 20 KB per chunk that is about 256 × 256 / 2 × 40 KB of cloning and serialisation per chunk, several GB of memory traffic for one job, all before the first entry is sent.
4. The commit body is cut by `Body::split_bytes`. For each statement `extract_statement` tests every parameter name against the statement (`contains_param`) and `byte_len` serialises the growing body again: quadratic in the number of statements, and `project` emits about twelve statements per document.
5. The step 6 "Entry limit" scenario passes because its 300 documents are a few bytes each.

**Fix.**

1. Size incrementally: `item_bytes(item)` already exists. Keep a running `bytes` per chunk (statement text plus `logged()` size, computed once per item) and compare with `max_bytes`; build the `Body` once per chunk at the end.
2. In `split_bytes`, collect the parameter names each statement references in one pass over the statement (`$name` tokens), then look those up in the map, instead of searching for every parameter in every statement; size each piece from the per-statement sizes.

**Trade-offs.** None: the output chunks are the same.

---

## M1. Snapshot exports are spooled to a predictable temp file on the writer

**Severity:** Medium. **Kind:** Scale / Security. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — snapshot](../scale.md#snapshot) step 2. Code: `http::export`, `http::recv_dump`, and `http::dump_path` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. A snapshot exports the reference database as SurrealQL text. `recv_dump` streams it to `std::env::temp_dir()/surrealastic-{pid}-{n}.surql`, then `import` posts the file and deletes it.
2. The writer host therefore needs free space equal to the largest database it ever rebuilds from, at the temp directory, which in a container is often a tmpfs: that is RAM. A 10 GB graph on a writer with a 1 GB limit is killed by its own export.
3. The name is predictable. `File::create` follows a symbolic link, so a local user who pre-creates `surrealastic-{pid}-1.surql` as a link to a file the writer's account can write makes the writer overwrite that file with the dump.

**Fix.**

1. Stream the export into the import without a file (pipe the response body into the request body once `L0` and `report_lost` have been read; `report_lost` reads the copy's own log, not the dump), or spool to a directory the operator configures (`REPL_SPOOL_DIR`) on disk with a free-space check.
2. If a file stays, create it with `tempfile::NamedTempFile` (already a dev-dependency) or `OpenOptions::create_new`, in a private directory.

**Trade-offs.** Streaming removes the retry-for-free of a spooled dump; a failed import is repeated with a new export, which is what a rebuild already does.

---

## M2. Reader inputs have no size limits

**Severity:** Medium. **Kind:** Security / DoS. **When:** Latent (needs a caller that forwards user text; the API is library-only today). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — read path](../scale.md#read-path). Code: `search`, `search_sql`, `exact`, `hydrate`, and `literal` in [query.rs](../../../../crates/venus-graph/src/query.rs); `guarded` in [router.rs](../../../../crates/surrealastic/src/router.rs).

**Flow.**

1. `search(router, layout, ws, words, k, offset, …)` builds `LIMIT {k + offset}`. Nothing caps `k`, `offset`, or `words.len()`; `saturating_add` makes `k = u32::MAX` a `LIMIT 4294967295`.
2. `literal` refuses `'`, `\`, and `;`, which keeps the text inside its string literal, but a megabyte of text is still a megabyte term for the analyzer on every shard, on a node capped at 1 GB.
3. `hydrate` then builds `FROM id1, id2, …` with every returned id, so the graph read scales with the same unbounded `k + offset`.
4. `exact` passes `norm` the same way (bounded to 20 rows, unbounded text), and `project` accepts a `doc_id` of any length (letters and digits only), which becomes part of every record id and of the item key.

**Fix.**

1. Cap `k` (for example 100), `offset` (for example 1 000), `words` and `norm` length (for example 512 bytes), and `doc_id` (for example 256 bytes); return an error past the cap.
2. Cap the hydrate batch to the hits actually returned after `skip(offset).take(k)`, which it already is, and assert it.

**Trade-offs.** A caller that needs more than the cap pages with `offset`.

---

## M3. Every connection signs in as SurrealDB root, and reads are not proved read-only

**Severity:** Medium. **Kind:** Security. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — protocol](../scale.md#protocol). Code: `link::dial` in [link.rs](../../../../crates/surrealastic/src/link.rs), `Router::read_set` and `spawn_query` in [router.rs](../../../../crates/surrealastic/src/router.rs), `accept_read` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. `link::dial` signs every WebSocket in as `Root` with `SURREAL_USER`/`SURREAL_PASS`: the lanes, the router's reads, the monitor's probe, and the maintenance connections all have full rights, DDL and `REMOVE DATABASE` included.
2. `Router::read_set` executes whatever `query` it is given; only `Layout::read` calls `accept_read`. `accept_read` checks for a leading `SELECT` and no `;`. A `SELECT` whose `FROM` or `WHERE` wraps a write subquery with `RETURN` passes it, so it does not prove the statement is read-only either.
3. There is no injection path from a caller today (`literal`, `accepted_rid`, and the alnum `doc_id` rule hold). The exposure is the absence of a second line: any future caller mistake on the read path is root.

**Fix.**

1. Define a SurrealDB user per namespace with the `Viewer` role (read-only) in `schema(set)`, and sign the router's and the monitor's connections in as that user (`SURREAL_READER_USER`/`SURREAL_READER_PASS`).
2. Have `Router::read_set` call `accept_read`, and make `accept_read` refuse the write keywords (`UPDATE`, `DELETE`, `CREATE`, `INSERT`, `UPSERT`, `RELATE`, `DEFINE`, `REMOVE`, `LET`, `SLEEP`) anywhere outside string literals, as a cheap first filter under the role.

**Trade-offs.** One more credential pair in the environment and one more user per database.

---

## M4. Bad inputs panic instead of failing the job

**Severity:** Medium. **Kind:** Robustness. **When:** Latent (the fixture block ids are `h1` and `h2`; the extractor comes with the next board). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** Code: `record_id` and `ident` in [body.rs](../../../../crates/surrealastic/src/body.rs), `quoted_bare`, `heading_id`, `mention_id`, and `plain_id` in [project.rs](../../../../crates/venus-graph/src/project.rs).

**Flow.**

1. `Body::upsert(id)` calls `record_id`, which is an `assert!(is_record_id(id))`. `Body::delete_range` asserts on the table name. `quoted_bare` asserts that a record-id part is non-empty letters, digits, or `_`.
2. The next board's extractor derives heading block ids from headings. A slug with a `-` (`# Getting-started` → `getting-started`) is the common case, and it is not accepted.
3. `project` runs inside the `serve` loop (`run_job`). The `assert!` panics that task; `main` has no catch, so the process exits. Every workspace served by that process loses its writer and its monitor until a supervisor restarts it, and the same document panics it again.

**Fix.**

1. Return errors (`anyhow::bail!("record id …")`) from `Body` builders and from `project`; `run_job` already marks an error that will repeat as `failed` (`repeats`), so add "record id" and "block id" to it.
2. Decide the block-id alphabet once (`[A-Za-z0-9_-]`, with `-` allowed), and make `Body`'s record-id parser accept it inside array keys.

**Trade-offs.** None.

---

## M5. Operator strings reach SurrealQL as identifiers, and `LIKE` patterns as wildcards

**Severity:** Medium. **Kind:** Security / hardening. **When:** Latent (operator-controlled inputs; a mistake rather than an attack). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — Postgres tables](../scale.md#postgres-tables) (`node_id` text, `database` text). Code: `guard::quote_ident` in [guard.rs](../../../../crates/surrealastic/src/guard.rs), `shard_database`, `ensure_wiki`, and `wiki_layout` in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs), `store::add_node` and `store::join_node` in [store.rs](../../../../crates/surrealastic/src/store.rs), `writer::built_database` in [writer.rs](../../../../crates/surrealastic/src/writer.rs).

**Flow.**

1. A workspace id from `VENUS_GRAPH_WORKSPACES` becomes the commit-set database name and, with `_{epoch}_{shard}`, every shard database name. A node id from `add_node` becomes part of every rebuilt database name (`{set}__{node}__f{fence}`).
2. `quote_ident` wraps a name that is not a bare identifier in `⟨…⟩`. That quoting has no escape for `⟩`, and the scripts are multi-statement, so a workspace id of `a⟩; REMOVE DATABASE ⟨b` yields `DEFINE DATABASE ⟨a⟩; REMOVE DATABASE ⟨b_1_0⟩` on every node. The same applies to a node id inside `REMOVE DATABASE IF EXISTS ⟨…⟩` when a rebuild cleans old names.
3. `wiki_layout` and `copy_pairs` count and list sets with `set_id LIKE '{db_id}%'`. `_` is a `LIKE` wildcard, and workspace ids contain `-` and tests contain `_`; a wiki's count can include another wiki's sets.
4. None of these inputs is validated at `serve`, `ensure_wiki`, `add_node`, or `join_node`.

**Fix.**

1. Validate a workspace id as a UUID (the product already uses UUIDs; tests may keep a documented `[a-z0-9]+` form) and a node id as `[0-9]+` at the entry points, before any name is built.
2. Use `starts_with(set_id, $1)` (or `left(...) = $1` with an escaped pattern) instead of `LIKE`, and escape `_` and `%` where `LIKE` stays.

**Trade-offs.** None.

---

## M6. The body rule is a denylist of four patterns

**Severity:** Medium. **Kind:** Security / hardening. **When:** Latent (no caller reaches the gaps today; every accepted statement is replayed onto every copy forever). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — body rule](../scale.md#body-rule). Code: `accept_sql`, `Body::statement`, and `Body::define` in [body.rs](../../../../crates/surrealastic/src/body.rs).

**Flow.**

1. `accept_sql` refuses `rand::`, `time::now`, `+=`, `-=`, a `CREATE` without an id, and the keywords `commit`, `cancel`, `begin`. `Body::statement` accepts any other statement.
2. What passes: the session variables `$session`, `$auth`, `$token`, `$scope` (different on every connection, so a body using one gives different rows on each copy and on each replay); `SLEEP` (holds the guarded transaction and the connection gate); DDL and `REMOVE` through `statement`, which is meant for data.
3. `Body::define` checks only the first word of each `;`-separated part, so `DEFINE TABLE x; REMOVE DATABASE y` is one "schema change".
4. Callers today are the layout's own statements and `project`, which are well formed. The rule is the only barrier between an owner's statement and every copy's disk, and it is a list of four known-bad strings.

**Fix.**

1. Allowlist the first keyword of each statement in a data body: `UPSERT`, `UPDATE`, `DELETE`, `RELATE`, `INSERT` (with ids), `LET`, `IF`, `FOR`, `RETURN`-free; refuse `$session`, `$auth`, `$token`, `$scope`, and `SLEEP` anywhere outside parameters.
2. `define` requires every part to start with `DEFINE` or `REMOVE` and `REMOVE` to name a table, index, field, or event (never `DATABASE` or `NAMESPACE`).

**Trade-offs.** An owner that needs a statement form outside the list extends the list, in one place, with a test.

---

## M7. A permanently failing job retries every second forever

**Severity:** Medium. **Kind:** Robustness. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [plan.md step 6](./plan.md#6-step-project) ("A failure that would repeat … marks the row `failed`"). Code: `claim_job`, `release_pending`, and `repeats` in [jobs.rs](../../../../crates/venus-graph/src/jobs.rs); the loop in [main.rs](../../../../crates/venus-graph/src/main.rs).

**Flow.**

1. A job fails on every attempt for a reason `repeats` does not know: a body the schema refuses, a send that times out (H2), a copy that keeps answering `gap`. `release_pending` sets the row back to `pending` with `attempts + 1`; nothing reads `attempts`.
2. `serve` claims the row again one second later. Each attempt re-sends the whole job to every copy.
3. `graph_jobs` has one row per workspace, and a pending row coalesces the next flush into it, so the wiki's later work waits behind the failing job for as long as it fails.
4. `claim_job` also runs `ensure_graph_jobs` (`CREATE TABLE IF NOT EXISTS`) on every call: DDL once a second per workspace.

**Fix.**

1. Cap `attempts` (for example 10); past the cap mark the row `failed` with `last_error`, which the next flush already turns back into `pending`.
2. Run `ensure_graph_jobs` once in `serve`, not in `claim_job`.

**Trade-offs.** A job that fails ten times waits for the next flush; an operator can reset the row.

---

## M8. A shard's backlog is loaded whole before anything is applied

**Severity:** Medium. **Kind:** Performance / OOM. **When:** Latent (a shard far behind: a long outage, or an epoch flip). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — shard cursor](../scale.md#shard-cursor) (takeover: "reads each shard's cursor and applies `_layout_commit` from the next lsn through the commit head"). Code: `rebuild_queue`, `read_fill`, `read_commits`, and `replay_tail` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. At open, `rebuild_queue` reads every commit after a shard's cursor with `read_commits`, which pages the reads but returns one `BTreeMap` holding all of them, each with its items' bodies.
2. The queue (`Inner.queue`) then holds all of them too, as `Pending` with `items: Vec<Item>`. A shard 200 000 commits behind with 10 KB per commit holds 2 GB twice.
3. `read_fill` does the same for the tail after `L0`, as a `Vec<Body>`, before the first body is written.
4. The durable side is bounded (`_layout_commit` keeps what the lowest cursor needs), so the fix is on the reader.

**Fix.**

1. Page the backlog: read and apply `REPL_CATCHUP_BATCH` commits (bounded by bytes, as in H3) before reading the next page; keep in the queue only the commits read but not yet applied.
2. `read_fill` writes each tail page as it is read.

**Trade-offs.** A takeover behind a large backlog makes progress in pages instead of after one long read, which is also what an operator wants to see.

---

## M9. The in-memory shard queue is unbounded during a search outage

**Severity:** Medium. **Kind:** Scale. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — write path](../scale.md#write-path) step 4 ("The queue is the writer's memory"). Code: `apply_in_order`, `drain_queue`, and `Inner.queue` in [layout.rs](../../../../crates/surrealastic/src/layout.rs).

**Flow.**

1. Both copies of a shard are down. Each commit acks on the commit set; `fan_out` finds no `in_sync` copy and pushes the commit's items for that shard onto `queue[shard]`, with their bodies.
2. Nothing bounds that list while the shard is away, and the commit set keeps accepting. An outage of a few hours on an active wiki holds every commit's projection in the writer's memory.
3. A restart loses nothing (`_layout_commit` rebuilds the queue), so the durable design holds; only the running writer's memory is unbounded.

**Fix.**

1. Bound the queue by bytes (the same `REPL_LOG_RETAIN` limits the durable queue has): past the bound, drop the queued items for that shard, record the shard as "needs refill", and let the pump refill it from `_layout_item` when a copy returns, exactly as a trimmed cursor does today (`trimmed_behind`).

**Trade-offs.** A long outage ends in one refill instead of a replay, which is what a long outage already costs on disk.

---

## M10. `rids` are deleted with no table allowlist

**Severity:** Medium. **Kind:** Security / poisoning. **When:** Live (needs a wrong `rids` from the owner or a manual edit of the commit set). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — the layout](../scale.md#the-layout) (`rids`: "the record ids or id ranges the body writes on a shard. They remove an item from a shard without a field scan"). Code: `shard_body` in [layout.rs](../../../../crates/surrealastic/src/layout.rs), `item_from` and `ItemPages::next` which read `rids` back.

**Flow.**

1. `shard_body` writes `FOR $layout_rid IN array::union($layout_prev, $rids) { DELETE type::record($layout_rid); }` for a delete, and the complement of it for an update, inside the guarded transaction. `$layout_rid` is any string the item row carried.
2. `rids` is stored in `_layout_item` and `_layout_commit` on the commit set and read back on every refill and replay, so one wrong entry is replayed onto every shard copy for as long as the commit is in the queue.
3. An entry such as `_repl_log:12`, `_layout_rids:{another key}`, or `page:{another doc}` deletes a row outside the item: a log row, another item's rid list (so that item can no longer shrink), or another document's page row.
4. `Layout::write` does not check `rids`; `project` builds them from `doc_id` and block ids, which are validated only by the panics of M4.

**Fix.**

1. At `Layout::write`, refuse an item whose `rids` entry is not a record id (`Body`'s parser) or names a table starting with `_`. Apply the same check when `rids` is read back before a refill or a replay.

**Trade-offs.** None.

---

## M11. Guard replies are recognised by substring in arbitrary server text

**Severity:** Medium. **Kind:** Robustness. **When:** Live, rare (needs a server error whose text contains a guard word). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** [scale.md — guarded write](../scale.md#guarded-write) (replies `ok`, `already`, `fenced`, `gap at N`, `divergent`). Code: `classify` in [guard.rs](../../../../crates/surrealastic/src/guard.rs), `parse_reply` and `reply_from_text` in [link.rs](../../../../crates/surrealastic/src/link.rs).

**Flow.**

1. The guard throws plain words: `THROW "fenced"`, `"divergent"`, `"gap at N"`. `classify` looks for those words anywhere in the error text of any statement of the script.
2. SurrealDB's type errors echo the value: a document whose `level` field received the text `divergent` produces `Found 'divergent' for field …`. The owner never writes such a body today; the schema's `level` is an `int` the owner sets.
3. When it happens, every copy's refusal reads as a guard `divergent`: `Reply::Out`, `note_out`, the copy `failed`, a snapshot from the reference, which refuses the same body and is rebuilt in turn. The job is re-run each second (M7), each run rebuilding every copy of the set.
4. `fail_kind` in the router has the same shape for `behind`, `timeout`, and `connection`.

**Fix.**

1. Give guard throws a marker no data error will contain: `THROW "surrealastic:fenced"`, `"surrealastic:gap:N"`, `"surrealastic:divergent"`, and match the marker. Keep the old words as a fallback for one release if a rolling upgrade needs it.

**Trade-offs.** None.

---

## M12. The HTTP client reads responses whole and has no response size cap

**Severity:** Medium. **Kind:** Security / OOM. **When:** Latent (a misbehaving or compromised node). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

**Where:** Code: `Request::send`, `Request::exchange`, `read_head`, and `Request::new` in [http.rs](../../../../crates/surrealastic/src/http.rs).

**Flow.**

1. `send` copies the whole response body into a `Vec<u8>` with no cap: the `/import` response (one status line per statement of the dump, so millions for a large database) and `/version`.
2. `recv_dump` streams to disk with no cap (M1).
3. `Request::new` splits the authority on the last `:`. An IPv6 literal (`[::1]:8000`) keeps its brackets, which `TcpStream::connect((&str, port))` does not resolve, and `ServerName::try_from` rejects; TLS and HTTP paths fail on such a URL while the WebSocket path may not.
4. The Basic credentials go into the header unescaped; a `SURREAL_USER` with a CR or LF injects a header line.

**Fix.**

1. Cap a response body at a few MB and the dump at `REPL_MAX_DUMP_BYTES`; fail past them.
2. Parse the authority with `SocketAddr` for bracketed IPv6, else host and port; refuse a header value with control characters.

**Trade-offs.** None.

---

## L1. Default root credentials and plaintext transport

**Severity:** Low. **Kind:** Security. **When:** Latent (dev publishes on loopback only). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`Config::from_env` defaults `SURREAL_USER`/`SURREAL_PASS` to `venus`/`venus`, and Compose does the same (`${SURREAL_PASS:-venus}`). Every node is a full SurrealDB server with root access on that credential, and the WebSocket and HTTP paths are plaintext unless the URL says `wss`/`https`.

**Fix.** Refuse to start when the credentials are the defaults and any node URL is not loopback; require `wss`/`https` for a non-loopback node (the design already says so; the code does not check).

---

## L2. Numeric environment values wrap silently

**Severity:** Low. **Kind:** Robustness. **When:** Latent (misconfiguration). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`env_u64("REPL_ENTRY_DOCS", 256) as u32` wraps: `4294967297` becomes `1`. The same cast serves `REPL_ENTRY_BYTES`, `REPL_CATCHUP_BATCH`, and `REPL_MAX_BUILDS_PER_NODE`; `graph_copies` is `as u32` too.

**Fix.** `u32::try_from(…)` with an error (or the default) on overflow, and a range check per value.

---

## L3. Error classes are guessed from message substrings

**Severity:** Low. **Kind:** Robustness. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`transient_message` and `resource_message` in [link.rs](../../../../crates/surrealastic/src/link.rs) and `fail_kind` in [router.rs](../../../../crates/surrealastic/src/router.rs) classify by `contains`. "timed out" inside a body's own error text makes a refusal look like a resource error (resent, not `refused`); "behind" in a statement error makes the router answer `behind` for a shard that is not behind; "connection" ejects a healthy node for 5 s. M11's marker fixes the guard; these lists should match on the engine's error *kind* where the SDK exposes one (`surrealdb::Error::Db` variants), and on a prefix otherwise.

---

## L4. `serve` handles only Ctrl-C

**Severity:** Low. **Kind:** Robustness. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`main` selects on `ctrl_c()`. A supervisor's SIGTERM ends the process without `Monitor::shutdown` (which releases the monitor lease at once) and without dropping the layouts; the stand-by process waits one lease (10 s) instead of taking over at once.

**Fix.** Select on `SIGTERM` as well and run the same shutdown path.

---

## L5. Small Postgres and SQL inefficiencies

**Severity:** Low. **Kind:** Performance. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

- Every function in [allocation.rs](../../../../crates/venus-graph/src/allocation.rs) opens its own `PgPool::connect` and never closes it; `serve` also opens one per call to `wiki_layout`.
- `store::layout_sets` filters with `left(set_id, length($1)) = $1`, which is not index-friendly; a `set_id >= $1 AND set_id < $1 || '{'` range (or a `db_id` column) uses the primary key.
- `store::pool_health` groups over every set of a pool on every call; it is called per health check, not per read, so this is minor.

---

## L6. Every entry is serialised several times per send

**Severity:** Low. **Kind:** Performance. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`Writer::write` calls `accept_sql(body.sql())` and `link::apply` calls it again on the same entry (each a `to_ascii_lowercase` of up to 4 MiB); `apply` then binds the parameters once for execution and again inside `logbody` (`Body::logged()`), so the wire message carries every parameter twice. `settle_short` and the catch-up replay repeat this per resend. Cache `sql()` and `logged()` on `Body` (or on `Entry`), check the rule once at `Writer::write`, and let the server derive the log row's `body` from the bound parameters in the script.

---

## L7. `journal.rs` has no checksum and is not wired in

**Severity:** Low. **Kind:** Design. **When:** Latent. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

[recover.md step 6](./recover.md#6-journal-storage) measured the segment journal; today only `journal_bench` uses it. If it is adopted: a record carries a magic word and lengths but no checksum, so a bit flip inside a body is replayed as a valid entry; `append` fsyncs per record (correct, and the reason to measure); `decode` bounds every length against the buffer (rechecked: no over-read).

**Fix.** Add a CRC32C over the record before adoption, and decide in [recover.md step 6](./recover.md#6-journal-storage) whether the module is kept.

---

## L8. Node ids sort as text

**Severity:** Low. **Kind:** Robustness. **When:** Latent (ten or more nodes). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`repl_node.node_id` is text and `load_copies`, `pool_nodes`, and `Writer::copies_at_head` order by it, so `10` sorts before `2`. "The first copy in node order" (`verify_rows` picks its reference that way) and every `ORDER BY node_id` are then not in numeric order. Deterministic, so not a correctness bug; an `ORDER BY node_id::bigint` (ids are digits) makes the order the one people read.

---

## L9. An epoch flip opens `in_sync` copies on empty databases

**Severity:** Low. **Kind:** Robustness. **When:** Latent (every graph copy wiped and rebuilt). **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`flip_epoch` inserts the new epoch's copies as `in_sync` before their databases exist. `ensure_schema` creates the databases, then `rebuild_queue` replays the history into them; until the replay ends, the copies are `in_sync` and empty, so a word search on the new epoch returns no rows from those shards with no `partial`. **Fix.** Insert the new epoch's copies as `joining` and let `rebuild_queue` (or `align_copy`) move them to `in_sync` once the replay reaches the head.

---

## L10. SQL text and node responses reach the log

**Severity:** Low. **Kind:** Security / info. **When:** Live. **Status:** Open. [Back to summary](#search-cluster-audit-design-code-and-security)

`query_json`, `exec`, and `raw` add the whole statement to the error context (`query {sql}`); `http::import` logs up to 400 characters of the node's response; `GraphOwner::lost` prints the tags. Read statements carry no data today, but a read built from a caller's text (M2) would, and an import response can echo rows. Keep the statement's first keyword and its length in the context, not its text; log tag counts, not tags.

---

## Doc updates

- [scale.md — defaults](../scale.md#defaults): `REPL_CATCHUP_BYTES` (H3), `REPL_LOG_ALERT_BYTES` (H4), a per-item size cap under `REPL_ENTRY_BYTES` (H2), `REPL_SPOOL_DIR` if a spool stays (M1), and the reader credential pair (M3).
- [scale.md — protocol](../scale.md#protocol): the probe resolves host names and speaks TLS (H1); guard replies carry a marker (M11).
- [scale.md — body rule](../scale.md#body-rule): the allowlist and the refused session variables (M6); `rids` are record ids of non-`_` tables (M10).
- [README — running `venus-graph serve`](./README.md#running-venus-graph-serve): workspace ids and node ids are validated (M5); the default credentials are refused off loopback (L1).

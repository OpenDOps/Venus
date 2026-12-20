//! Step 5 checks that do not need a database.
//! `cargo test -p surrealastic --test layout`
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::fs;
use std::path::Path;

use surrealastic::{log_tail_start, pack_items, shard_for, shards_for, Body, Item};

fn item(key: i64) -> Item {
    Item {
        key,
        item: format!("item-{key}"),
        tag: "t".into(),
        rids: vec![format!("row:{key}")],
        body: Body::new().upsert(&format!("row:{key}"), serde_json::json!({ "n": key })),
        delete: false,
    }
}

#[test]
fn modulo() {
    for key in 0..10 {
        assert_eq!(shard_for(key, 2).unwrap(), (key % 2) as i32, "key {key}");
    }
    let forward: Vec<Item> = (0..10).map(item).collect();
    let mut backward = forward.clone();
    backward.reverse();
    assert_eq!(placed(&forward), placed(&backward));
}

fn placed(items: &[Item]) -> Vec<(i64, i32)> {
    let mut pairs: Vec<_> = items
        .iter()
        .map(|item| (item.key, shard_for(item.key, 2).unwrap()))
        .collect();
    pairs.sort();
    pairs
}

#[test]
fn dual_grouping() {
    assert_eq!(shards_for(2, 2, Some(4)).unwrap(), vec![0, 2]);
    assert_eq!(shards_for(1, 2, Some(4)).unwrap(), vec![1]);
    assert_eq!(shards_for(6, 2, Some(4)).unwrap(), vec![0, 2]);
}

#[test]
fn entry_limit() {
    let items: Vec<Item> = (0..300).map(|n| item(n * 2)).collect();
    let packs = pack_items(items, 256, 4 * 1024 * 1024);
    assert_eq!(packs.len(), 2);
    assert!(packs.iter().all(|pack| pack.len() <= 256));
    assert!(packs.iter().all(|pack| {
        pack.iter()
            .map(|item| item.body.logged().to_string().len())
            .sum::<usize>()
            < 4 * 1024 * 1024
    }));
    assert_eq!(packs[0].len() + packs[1].len(), 300);
}

#[test]
fn schema_define_refuses_non_ddl() {
    let err = Body::new()
        .define("UPSERT probe:1 CONTENT { n: 1 };")
        .expect_err("dml");
    assert!(err.to_string().contains("non-DDL"), "{err}");
    assert!(Body::new().define("DEFINE TABLE probe SCHEMALESS;").is_ok());
    assert!(Body::new().define("REMOVE TABLE probe;").is_ok());
}

#[test]
fn refill_log_starts_after_l0() {
    assert_eq!(log_tail_start(40), 41);
    assert!(log_tail_start(0) > 0);
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/layout.rs")).unwrap();
    assert!(
        !source.contains("_repl_log:1") && !source.contains("_repl_log:0"),
        "refill must not read the log from the start"
    );
    assert!(
        source.contains("note_health(&set_id, false)"),
        "a shard write must not open a TCP probe"
    );
}

/// The probe timer's per-set pass does no TCP and does not wait for catch-up.
#[test]
fn probe_set_does_no_network() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/layout.rs")).unwrap();
    let body = source
        .split("async fn probe_set(")
        .nth(1)
        .expect("probe_set")
        .split("\n    async fn ")
        .next()
        .unwrap();
    for word in [
        "node_ready(",
        "catch_up_copy(",
        "cluster.copies(",
        "timeout(",
        "spawn_blocking",
    ] {
        assert!(!body.contains(word), "probe_set does {word}");
    }
    assert!(
        body.contains("start_catch_up("),
        "probe_set must queue catch-up and move on"
    );
}

/// One tick probes each node once, concurrently, then recovers from memory.
#[test]
fn probe_all_probes_nodes_once() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/layout.rs")).unwrap();
    let body = source
        .split("async fn probe_all(")
        .nth(1)
        .expect("probe_all")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        body.contains("probe_urls(") && body.contains("all_copy_urls("),
        "probe_all must TCP-probe unique nodes before probe_set"
    );
    assert!(
        !body.contains("node_ready("),
        "probe_all must not dial per set"
    );
}

/// A layout read uses memory for homes and copy state: no Postgres query and no
/// TCP probe per read.
#[test]
fn layout_read_stays_in_memory() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/layout.rs")).unwrap();
    let body = source
        .split("async fn read_shard(")
        .nth(1)
        .expect("read_shard")
        .split("\n    async fn ")
        .next()
        .unwrap();
    for word in ["cluster.copies(", "load_set(", "node_ready(", "pool()"] {
        assert!(!body.contains(word), "read_shard calls {word}");
    }
    let cluster =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cluster.rs")).unwrap();
    assert!(
        !cluster.contains("pub async fn read("),
        "Cluster::read loaded the map from Postgres per call"
    );
}

/// Item and commit tables are read by key range, never by offset or by a scan
/// of the whole table.
#[test]
fn layout_tables_read_by_key_range() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/layout.rs")).unwrap();
    for word in [" START ", " START {"] {
        assert!(!source.contains(word), "layout.rs pages by offset: {word}");
    }
    for scan in ["FROM _layout_item ", "FROM _layout_commit "] {
        assert!(!source.contains(scan), "layout.rs scans a table: {scan}");
    }
    assert!(source.contains("_layout_item:{key}.."));
    assert!(source.contains("_layout_commit:{next}..={end}"));
}

/// review L6: retention's age cutoff is taken on the copy, in the query, not
/// built from the writer's clock.
#[test]
fn age_retention_reads_the_copys_clock() {
    let writer =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let aged = writer
        .split("async fn aged_through(")
        .nth(1)
        .expect("aged_through")
        .split("\n    }\n")
        .next()
        .unwrap();
    assert!(
        aged.contains("at < time::now()"),
        "the age cutoff must be the copy's time::now()"
    );
    for clock in ["SystemTime", "iso_secs(", "epoch()"] {
        assert!(
            !aged.contains(clock),
            "the age cutoff reads the writer's clock: {clock}"
        );
    }
}

/// Snapshot export writes the HTTP body to a temp file as it arrives. Import
/// sends from that file and deletes it. The dump is never a `String`.
#[test]
fn snapshot_streams_the_dump() {
    let http =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/http.rs")).unwrap();
    let export = http
        .split("pub(crate) async fn export(")
        .nth(1)
        .expect("export")
        .split("\npub(crate) async fn ")
        .next()
        .unwrap();
    assert!(
        export.contains("recv_dump()") && export.contains("Dump"),
        "export must stream into a Dump file"
    );
    assert!(
        !export.contains("String"),
        "export still returns the dump as a String"
    );
    let import = http
        .split("pub(crate) async fn import(")
        .nth(1)
        .expect("import")
        .split("\nstruct ")
        .next()
        .unwrap();
    assert!(
        import.contains("dump: Dump") && import.contains("&mut dump.file"),
        "import must send the dump from the handle the export wrote through (M16)"
    );
    assert!(
        http.contains("Content-Length: {len}"),
        "import must set Content-Length to the file size"
    );
    assert!(
        import.contains("drop(dump)") || import.contains("remove_file"),
        "import must delete the dump file"
    );
    assert!(
        http.contains("copy_capped(send, stream") && !http.contains("read_to_end"),
        "http.rs must copy the dump in a buffer under the deadline, not read it whole (M16)"
    );
    let writer =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let snap = writer
        .split("async fn snapshot(")
        .nth(1)
        .expect("snapshot")
        .split("\nfn ")
        .next()
        .unwrap();
    assert!(
        snap.contains("http::export(") && snap.contains("http::import("),
        "snapshot must export then import"
    );
    assert!(
        !snap.contains("dump.clone()") && !snap.contains("String"),
        "snapshot held the dump as a String"
    );
}

/// Live writes, resends, holes, and catch-up share one `Arc<Entry>` per issued
/// lsn. The body is not cloned per copy or into the apply task.
#[test]
fn send_shares_the_entry() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    assert!(
        source.contains("entry: Arc<Entry>"),
        "Job::Entry must hold Arc<Entry>"
    );
    assert!(
        !source.contains("entry.clone()") && !source.contains("hole.clone()"),
        "writer.rs cloned Entry instead of sharing Arc"
    );
    let write = source
        .split("async fn write(")
        .nth(1)
        .expect("write")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        write.contains("Arc::new(entry)") && write.contains("Arc::clone(&entry)"),
        "write must wrap the issued entry once and share it with each lane"
    );
    for (sig, share) in [
        ("async fn send(", "Arc::clone(&entry)"),
        ("async fn settle_short(", "Arc::clone(&entry)"),
        ("async fn land_hole(", "Arc::clone(&hole)"),
        ("async fn catch_up(", "Arc::new(entry)"),
    ] {
        let body = source
            .split(sig)
            .nth(1)
            .unwrap_or_else(|| panic!("{sig}"))
            .split("\n    async fn ")
            .next()
            .unwrap();
        assert!(body.contains(share), "{sig} must share the entry ({share})");
    }
}

/// One send does not lock a shared map or run test hooks in production.
#[test]
fn send_does_not_lock_per_copy() {
    let writer =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let send = writer
        .split("async fn send(")
        .nth(1)
        .expect("send")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        send.contains("enter(&self.inflight, &self.peak)"),
        "send must use the lane's atomics"
    );
    assert!(
        !send.contains("lock("),
        "send still locks a shared in-flight map"
    );
    assert!(
        send.contains("self.cluster.disconnect(&self.node_id).await"),
        "a send that times out must disconnect the live socket, not leave it mid-query"
    );
    assert!(
        send.contains("#[cfg(feature = \"fault\")]")
            && send.contains("count_send(")
            && send.contains("take_fault("),
        "count_send and take_fault must be fault-only"
    );
    let enter = writer
        .split("fn enter(")
        .nth(1)
        .expect("enter")
        .split("\nfn ")
        .next()
        .unwrap();
    assert!(
        enter.contains("fetch_add") && enter.contains("fetch_max") && !enter.contains("lock"),
        "enter must bump lane atomics without a map"
    );
    let cluster =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cluster.rs")).unwrap();
    assert!(
        cluster.contains("#[cfg(feature = \"fault\")]\n    pub(crate) fn take_fault("),
        "take_fault must not compile in production"
    );
    assert!(
        cluster.contains("#[cfg(feature = \"fault\")]\n    pub(crate) fn count_send("),
        "count_send must not compile in production"
    );
}

/// The occupied gate and the lsn issue share one lock; `Unsettle` exists
/// before any lane send. A lane that is closed before any lane took the entry
/// rolls the head back; one that closes after an earlier lane took it does
/// not (the entry's outcome is then unknown).
#[test]
fn write_gate_and_unsettle_cover_l1_l2() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let write = source
        .split("async fn write(")
        .nth(1)
        .expect("write")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        !write.contains("has an unsettled lsn"),
        "write still fails instead of waiting at the occupied gate"
    );
    let insert = write.find("unsettled.insert").expect("insert unsettled");
    let guard = write.find("Unsettle {").expect("Unsettle guard");
    let send = write.find(".send(Job::Entry").expect("lane send");
    assert!(
        insert < guard && guard < send,
        "Unsettle must be created after insert and before any send"
    );
    let closed = write
        .split(".is_err()")
        .nth(1)
        .expect("closed lane branch")
        .split("anyhow::bail!(\"lane closed\")")
        .next()
        .unwrap()
        .to_string();
    let first_lane = closed.find("waits.is_empty()").expect("no lane took it");
    let rollback = closed.find("entry.prev_fence").expect("head rolls back");
    assert!(
        first_lane < rollback,
        "the head rolls back only while no lane took the entry: {closed}"
    );
}

/// Nobody confirmed the entry. Only the outcome scale.md calls unknown (a
/// send that left a socket and went unanswered, or every copy behind an
/// earlier lsn that is still unsettled) keeps the lsn occupied for
/// `settle_short`. When nothing can hold the entry, the head moves back or is
/// rederived and the call fails, as before.
#[test]
fn an_unknown_outcome_is_resent_not_rolled_back() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let write = source
        .split("pub async fn write(")
        .nth(1)
        .expect("write")
        .split("\n    async fn ")
        .next()
        .unwrap();
    let decided = write
        .split("nobody_committed(")
        .nth(1)
        .expect("the outcome is decided by the scale.md boundary")
        .split("// Short of ack.")
        .next()
        .unwrap()
        .to_string();
    let guard = decided
        .find("if !matches!(nobody, Nobody::Unknown) {")
        .expect("only the unknown outcome is left to settle_short");
    let hole = decided.find("queue_hole").expect("hole");
    let rollback = decided.find("rollback_head").expect("head rolls back");
    let rederive = decided.find("rederive_head").expect("head rederived");
    assert!(
        guard < hole && hole < rollback && rollback < rederive,
        "the head moves back only when no send left a socket: {decided}"
    );
    assert!(
        write.contains("if left_the_socket(err) {"),
        "a miss must count as unknown only when its send left the socket"
    );
}

/// Occupied-lsn resend: first round is immediate, pending copies are queued
/// before any reply is awaited, and retries start shorter than the probe.
/// Occupied-gate waiters and catch-up's source wait sleep on `Notify`.
/// `snapshot_hold_point` stays a 20 ms poll (the test hook).
#[test]
fn occupied_gate_and_source_wait_use_notify() {
    let writer =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let write = writer
        .split("async fn write(")
        .nth(1)
        .expect("write")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        write.contains("gate.notified()") && !write.contains("from_millis(20)"),
        "occupied gate must wait on Notify, not a 20 ms poll"
    );
    let catch_up = writer
        .split("async fn catch_up(&self, job: &CatchUp)")
        .nth(1)
        .expect("catch_up")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        catch_up.contains("self.applied.notified()") && !catch_up.contains("from_millis(20)"),
        "source wait must listen for applied Notify, not poll every 20 ms"
    );
    let settle = writer
        .split("async fn settle(&self, set_id: &str, lsn: i64)")
        .nth(1)
        .expect("settle")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        settle.contains("notify_waiters()"),
        "settle must wake occupied-gate waiters"
    );
    let send = writer
        .split("async fn send(")
        .nth(1)
        .expect("send")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        send.contains("leave_send()"),
        "send must leave through leave_send so the source wait can wake"
    );
    let leave_send = writer
        .split("fn leave_send(")
        .nth(1)
        .expect("leave_send")
        .split("async fn send(")
        .next()
        .unwrap();
    assert!(
        leave_send.contains("applied.notify_waiters()"),
        "leave_send must notify waiters after each applied entry"
    );
    let cluster =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cluster.rs")).unwrap();
    let hold = cluster
        .split("pub(crate) async fn snapshot_hold_point(")
        .nth(1)
        .expect("snapshot_hold_point")
        .split("\n    pub")
        .next()
        .unwrap();
    assert!(
        hold.contains("from_millis(20)"),
        "snapshot_hold_point is the test hook; it stays a poll"
    );
}

/// A write polls each copy's `oneshot` in `FuturesUnordered`. It does not spawn
/// a task per copy to forward the reply. Leftovers go to `settle_late` as that
/// set, which drains them on one task.
#[test]
fn write_replies_are_not_a_task_per_copy() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let write = source
        .split("pub async fn write(")
        .nth(1)
        .expect("write")
        .split("\n    async fn ")
        .next()
        .unwrap();
    let replies = write
        .split("let mut replies = FuturesUnordered::new()")
        .nth(1)
        .expect("FuturesUnordered");
    let loop_end = replies.find("if fenced {").expect("after the reply loop");
    let collection = &replies[..loop_end];
    assert!(
        collection.contains("replies.next()") && !collection.contains("tokio::spawn"),
        "write still spawns a task to forward each copy's reply"
    );
    let late = source
        .split("fn settle_late<")
        .nth(1)
        .expect("settle_late")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        late.contains("FuturesUnordered")
            && late.contains("replies.next()")
            && !late.contains("mpsc"),
        "settle_late must drain the leftover FuturesUnordered, not a channel of spawned tasks"
    );
}

/// `Unsettle::drop` spawns only when a Tokio runtime is present.
#[test]
fn unsettle_drop_uses_try_current() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let body = source
        .split("impl Drop for Unsettle")
        .nth(1)
        .expect("Unsettle drop")
        .split("fn refused_or_failed")
        .next()
        .unwrap();
    let current = body.find("try_current()").expect("try_current");
    let spawn = body.find(".spawn(").expect("spawn");
    assert!(
        current < spawn && !body.contains("tokio::spawn"),
        "Drop must spawn only after Handle::try_current succeeds"
    );
}

/// `repl_state_row` fails a statement error instead of treating empty text as
/// no row (recover-5 H1).
#[test]
fn repl_state_row_checks_the_response() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/link.rs")).unwrap();
    let body = source
        .split("pub async fn repl_state_row(")
        .nth(1)
        .expect("repl_state_row")
        .split("\n/// ")
        .next()
        .unwrap();
    assert!(
        body.contains(".check()") && body.contains("missing_ns_or_db"),
        "a statement error must be Err; a missing database is no row"
    );
    assert!(
        body.contains("state-fail"),
        "the one-shot throw must go through check, not skip it"
    );
}

/// An empty catch-up log read re-reads the source's `_repl:state` instead of
/// trusting the job's stale `source_applied`.
#[test]
fn catch_up_empty_read_uses_live_source_state() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let body = source
        .split("async fn catch_up(&self, job: &CatchUp)")
        .nth(1)
        .expect("catch_up")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        body.contains("catch-up source state") && body.contains("from <= source_now"),
        "empty log read must decide snapshot vs wait from live _repl:state"
    );
    assert!(
        !body.contains("from <= source_applied"),
        "snapshot decision still uses the job's stale source_applied"
    );
}

/// Catch-up `start` writes `repl_copy` only when the copy was `in_sync`.
#[test]
fn catch_up_start_writes_state_only_when_it_changes() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let body = source
        .split("/// Queue a catch-up job on the copy's lane")
        .nth(1)
        .expect("start")
        .split("/// The job ended.")
        .next()
        .unwrap();
    let gate = body.find("if write_lagging").expect("write_lagging gate");
    let pg = body.find("set_copy_state").expect("set_copy_state");
    assert!(
        gate < pg && body.contains("copy.state == \"in_sync\""),
        "start must write Postgres only when the copy was in_sync"
    );
}

/// A `gap` that starts catch-up must not leave the copy in `still` for another
/// resend of the same entry, and a copy already catching is not sent to.
#[test]
fn settle_short_does_not_resend_behind_catch_up() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let body = source
        .split("async fn settle_short(")
        .nth(1)
        .expect("settle_short")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        body.contains("Ok(_) => catching.push(node)"),
        "a gap that starts catch-up must not still.push the copy"
    );
    assert!(
        body.contains("copy_catching"),
        "settle_short must skip copies that already have catch-up on the lane"
    );
}

#[test]
fn settle_short_resends_pending_together() {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/writer.rs")).unwrap();
    let body = source
        .split("async fn settle_short(")
        .nth(1)
        .expect("settle_short")
        .split("\n    async fn ")
        .next()
        .unwrap();
    assert!(
        body.contains("if !first_round"),
        "settle_short slept before the first resend"
    );
    assert!(
        body.contains("JoinSet::new()"),
        "settle_short must await pending replies together"
    );
    assert!(
        body.contains("FIRST_RESEND"),
        "settle_short must start retries shorter than the probe interval"
    );
}

#[test]
fn no_field_hash() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = 0_u32;
    visit(&root, &mut |path| {
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            return;
        }
        let text = fs::read_to_string(path).unwrap();
        assert!(!text.contains("doc_id"), "{}", path.display());
        assert!(!text.contains("sha256"), "{}", path.display());
        files += 1;
    });
    assert!(files >= 8, "walked {files} sources");
}

#[test]
fn shard_for_zero_returns_err() {
    assert!(shard_for(1, 0).is_err());
    assert!(shard_for(1, -1).is_err());
    assert!(shards_for(1, 0, None).is_err());
    assert!(shards_for(1, 2, Some(0)).is_err());
    assert!(shards_for(1, 2, Some(-2)).is_err());
}

fn visit(dir: &Path, each: &mut dyn FnMut(&Path)) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            visit(&path, each);
        } else {
            each(&path);
        }
    }
}

//! recover.md step 1 (catch-up), on plain scratch sets. Profile `graph` search
//! nodes and a scratch Postgres.
//! `cargo test -p surrealastic --test recover --features fault`
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use surrealastic::{
    apply, built_database, built_databases, log_ids, raw, remove_database, repl_state_row,
    shard_set_id, ApplyStatus, Body, BoxFut, Cluster, Config, Entry, Fault, Health, Item, Layout,
    LayoutRow, Monitor, Owner, SetRow, SnapshotStage, Writer, BASE_TAG, HOLE_TAG,
};

mod common;

const A: (&str, &str) = ("n28731", "http://127.0.0.1:28731");
const B: (&str, &str) = ("n28732", "http://127.0.0.1:28732");
const NS: &str = "search";

struct World {
    pg: String,
}

unsafe extern "C" {
    fn atexit(cb: extern "C" fn()) -> i32;
}

static PG_NAME: Mutex<String> = Mutex::new(String::new());

extern "C" fn remove_pg() {
    let Ok(name) = PG_NAME.lock() else { return };
    if name.is_empty() {
        return;
    }
    let _ = Command::new("docker")
        .args(["rm", "-f", name.as_str()])
        .output();
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .current_dir(repo_root())
        .output()
        .unwrap_or_else(|err| panic!("docker {}: {err}", args.join(" ")))
}

/// Both search nodes up and healthy, over a container Docker still reports
/// `unhealthy` (`common::compose_up_wait`).
fn search_up() {
    common::compose_up(&["surreal-search-0", "surreal-search-1"], 300, "search");
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        search_up();
        let name = format!("surrealastic-recover-pg-{}", std::process::id());
        let _ = docker(&["rm", "-f", &name]);
        let started = docker(&[
            "run",
            "-d",
            "--name",
            &name,
            "-e",
            "POSTGRES_USER=venus",
            "-e",
            "POSTGRES_PASSWORD=venus",
            "-e",
            "POSTGRES_DB=venus",
            "-p",
            "127.0.0.1::5432",
            "postgres:16",
        ]);
        assert!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
        let mapped = docker(&["port", &name, "5432"]);
        let host_port = String::from_utf8_lossy(&mapped.stdout)
            .trim()
            .rsplit(':')
            .next()
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let pg = format!("postgres://venus:venus@127.0.0.1:{host_port}/venus?sslmode=disable");
        *PG_NAME.lock().unwrap_or_else(|err| err.into_inner()) = name.clone();
        unsafe {
            atexit(remove_pg);
        }
        for _ in 0..60 {
            let ready = docker(&[
                "exec", &name, "psql", "-U", "venus", "-d", "venus", "-c", "SELECT 1",
            ]);
            if ready.status.success() {
                return World { pg };
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        panic!("postgres did not become ready");
    })
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

fn service_id(service: &str) -> String {
    let out = docker(&["compose", "ps", "-q", service]);
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// `docker stop` for the life of the value, `docker start` on drop.
/// A stopped search container and its port. Dropping it starts the
/// container and waits until it answers, so the next test does not begin
/// while the node is still booting.
struct Stopped(String, u16);

impl Stopped {
    fn search_0() -> Self {
        Self::stop("surreal-search-0", 28731)
    }

    fn search_1() -> Self {
        Self::stop("surreal-search-1", 28732)
    }

    fn stop(service: &str, port: u16) -> Self {
        let id = service_id(service);
        let out = docker(&["stop", "-t", "1", &id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Self(id, port)
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = docker(&["start", &self.0]);
        // No panic here: a drop during unwinding would abort the run.
        let _ = port_ready(self.1);
    }
}

fn wait_port(port: u16) {
    assert!(port_ready(port), "port {port} did not answer /health");
}

/// Up to a minute for `/health` on `port` to answer.
fn port_ready(port: u16) -> bool {
    for _ in 0..120 {
        let out = Command::new("curl")
            .args([
                "-sf",
                "--max-time",
                "2",
                &format!("http://127.0.0.1:{port}/health"),
            ])
            .output();
        if out.map(|o| o.status.success()).unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn config() -> Config {
    let mut config = Config::from_env();
    // Copies here are placed by hand; rendezvous placement (step 12) would move them.
    config.place = false;
    config.lease = Duration::from_secs(120);
    config.renew = Duration::from_secs(30);
    config.lag_entries = 100_000;
    config.lag = Duration::from_secs(600);
    // Occupied-lsn resends start at once, then 50 ms doubling to this cap.
    config.probe = Duration::from_millis(200);
    // Earlier scenarios read `_repl_log` after every copy has applied it.
    // They call `retain` when the trim itself is the point.
    config.retain_log = false;
    config
}

async fn cluster() -> Cluster {
    cluster_with(config()).await
}

async fn cluster_with(config: Config) -> Cluster {
    Cluster::connect(&world().pg, config)
        .await
        .expect("cluster")
}

fn uuid_ish() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{n:x}{:x}", std::process::id())
}

/// A plain set: copies on :28731 and :28732, the given `ack`. Neither a commit
/// set nor a layout shard.
async fn plain_set(cluster: &Cluster, ack: i32) -> (String, String) {
    let id = format!("r{}", uuid_ish());
    let database = format!("recover_{}", uuid_ish());
    for ((node, url), zone) in [A, B].into_iter().zip(["z1", "z2"]) {
        cluster
            .upsert_node(node, "search", url, zone, 1, "up")
            .await
            .unwrap();
    }
    cluster
        .upsert_set(&SetRow {
            set_id: id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 2,
            ack,
            lease: format!("writer:{id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B] {
        cluster.upsert_copy(&id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&id).await.unwrap();
    (id, database)
}

async fn drop_set(cluster: &Cluster, database: &str) {
    for (node, url) in [A, B] {
        let _ = remove_database(cluster, node, url, NS, database).await;
        remove_built(cluster, database, (node, url)).await;
    }
}

/// Each entry replaces one row, so the last body wins and two copies with the
/// same rows hold the same data.
fn doc(n: i64) -> Body {
    Body::new().upsert(&format!("item:{}", n % 7), serde_json::json!({ "n": n }))
}

async fn write_n(writer: &Writer, set_id: &str, from: i64, to: i64) {
    for n in from..=to {
        writer.write(set_id, doc(n), "t").await.expect("write");
    }
}

async fn live(cluster: &Cluster, node: &str, database: &str) -> String {
    cluster.live_database(node, database).await
}

async fn applied(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> i64 {
    let database = live(cluster, node, database).await;
    let text = raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT VALUE applied_lsn FROM ONLY _repl:state;",
    )
    .await
    .unwrap_or_default();
    text.trim()
        .trim_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(0)
}

async fn rows(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> String {
    let database = live(cluster, node, database).await;
    raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT id, n FROM item ORDER BY id;",
    )
    .await
    .unwrap()
}

async fn state(cluster: &Cluster, set_id: &str, node: &str) -> String {
    cluster
        .copies(set_id)
        .await
        .unwrap()
        .into_iter()
        .find(|copy| copy.node_id == node)
        .unwrap()
        .state
}

/// Why the copy is `failed`, as `repl_copy.reason` records it.
async fn reason(cluster: &Cluster, set_id: &str, node: &str) -> Option<String> {
    cluster
        .copies(set_id)
        .await
        .unwrap()
        .into_iter()
        .find(|copy| copy.node_id == node)
        .unwrap()
        .reason
}

/// The copies hold the same log, position, and rows, and :28732 is `in_sync`.
async fn same_copies(cluster: &Cluster, set_id: &str, database: &str, head: i64) {
    assert_eq!(applied(cluster, A, database).await, head, ":28731 position");
    assert_eq!(applied(cluster, B, database).await, head, ":28732 position");
    let want: Vec<i64> = (1..=head).collect();
    for (node, url) in [A, B] {
        let database = live(cluster, node, database).await;
        let log = log_ids(cluster, node, url, NS, &database, 1, head + 10)
            .await
            .unwrap();
        assert_eq!(log, want, "{node} log");
    }
    assert_eq!(
        rows(cluster, A, database).await,
        rows(cluster, B, database).await,
        "rows differ"
    );
    assert_eq!(state(cluster, set_id, B.0).await, "in_sync");
    assert_eq!(cluster.health(set_id).await.unwrap(), Health::Green);
}

/// Catch-up: :28732 misses two entries while stopped. Once it answers, only
/// the `_repl_log` entries after its position N are read from :28731 and
/// replayed. The copy is `in_sync` and the set is green.
#[tokio::test]
async fn catch_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    let n = 3;
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 4, 5).await;
        assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    }
    wait_port(28732);
    writer.catch_up(&set_id).await.expect("catch-up");
    assert_eq!(
        writer.catch_up_reads(&set_id).await,
        vec![(n + 1, 5)],
        "only the entries after N are read"
    );
    same_copies(&cluster, &set_id, &database, 5).await;
    assert_eq!(cluster.snapshots(), 0, "catch-up must not snapshot");
    drop_set(&cluster, &database).await;
}

/// Catch-up `start` writes `repl_copy` only when the copy was `in_sync`.
/// Already `lagging` (the probe's usual case) is a no-op; a `gap` from
/// `in_sync` still writes, then `finish` writes `in_sync`.
#[tokio::test]
async fn catch_up_start_writes_state_only_when_it_changes() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;

    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    let pg = cluster.copy_state_writes();
    writer.catch_up(&set_id).await.expect("catch-up");
    assert_eq!(
        cluster.copy_state_writes() - pg,
        1,
        "start wrote lagging for a copy already lagging; only finish should write in_sync"
    );
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");

    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    let pg = cluster.copy_state_writes();
    write_n(&writer, &set_id, 4, 4).await;
    until_in_sync(&cluster, &set_id, &database, 4).await;
    assert_eq!(
        cluster.copy_state_writes() - pg,
        2,
        "in_sync → lagging on gap must still write, then finish in_sync"
    );
    drop_set(&cluster, &database).await;
}

/// Batch: :28732 misses 1 200 entries. Catch-up reads them in three ranges of
/// at most `REPL_CATCHUP_BATCH` (500), in order.
#[tokio::test]
async fn batch() {
    let _guard = lock();
    // An earlier test may have restarted :28732; it must answer the claim.
    wait_port(28732);
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 1).await;
    // `ack` 1 returns on the fastest copy, and a copy that missed the claim is
    // lagging: :28732 must hold 1 before it stops, or catch-up rightly starts at 1.
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 1 {
        assert!(Instant::now() < deadline, ":28732 never reached 1");
        let _ = writer.catch_up(&set_id).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let before = writer.catch_up_reads(&set_id).await.len();
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 2, 1201).await;
    }
    wait_port(28732);
    writer.catch_up(&set_id).await.expect("catch-up");
    let reads = writer.catch_up_reads(&set_id).await.split_off(before);
    assert_eq!(
        reads,
        vec![(2, 501), (502, 1001), (1002, 1201)],
        "{reads:?}"
    );
    assert!(reads.iter().all(|(from, to)| to - from < 500));
    same_copies(&cluster, &set_id, &database, 1201).await;
    assert_eq!(cluster.snapshots(), 0, "catch-up must not snapshot");
    drop_set(&cluster, &database).await;
}

/// scale-audit L16: a copy removed while its catch-up is mid-flight. :28732
/// misses 1 200 entries; its catch-up reads the first `_repl_log` range and is
/// held on the first entry it replays. The copy is removed as placement removes
/// one (the writer forgets it), then the send is released. The job ends once
/// the batch it is in is sent: no further range is read from :28731 for a copy
/// that is gone, and it ends with an error, as a stopped job does. Before the
/// change it read all three ranges and brought the removed copy to the head.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_removed_copy_stops_its_catch_up_at_the_next_batch() {
    let _guard = lock();
    // An earlier test may have restarted :28732; it must answer the claim.
    wait_port(28732);
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 1).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 1 {
        assert!(Instant::now() < deadline, ":28732 never reached 1");
        let _ = writer.catch_up(&set_id).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 2, 1201).await;
    }
    wait_port(28732);
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging so catch-up picks the copy");
    // The first replayed entry waits in its send. The range it belongs to was
    // read from :28731 before that; the next one is read only once this batch
    // was sent.
    cluster.set_fault(&set_id, B.0, Some(Fault::HoldSend));
    let job = tokio::spawn({
        let (writer, set_id) = (std::sync::Arc::clone(&writer), set_id.clone());
        async move { writer.catch_up(&set_id).await }
    });
    let held = Instant::now() + Duration::from_secs(10);
    while cluster.hold_sends(&set_id, B.0) == 0
        || writer.catch_up_reads(&set_id).await != vec![(2, 501)]
    {
        assert!(
            Instant::now() < held,
            "the catch-up was not held in its first batch"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Placement removed the copy: its row is gone and the writer forgot it.
    writer.force_removed(&set_id, B.0).await;
    assert!(
        !writer.is_catching(&set_id, B.0).await,
        "the copy left the set"
    );
    cluster.set_fault(&set_id, B.0, None);
    let out = tokio::time::timeout(Duration::from_secs(60), job)
        .await
        .expect("the job must end")
        .unwrap();
    let reads = writer.catch_up_reads(&set_id).await;
    assert_eq!(
        reads,
        vec![(2, 501)],
        "L16: the removed copy's job read on past the batch it was in ({out:?})"
    );
    assert_eq!(
        applied(&cluster, B, &database).await,
        501,
        "L16: the removed copy was replayed past the batch it was in"
    );
    assert!(
        format!("{out:?}").contains("copy removed"),
        "L16: a cancelled job ends with its error, as a stopped one does: {out:?}"
    );
    assert_eq!(cluster.snapshots(), 0, "catch-up must not snapshot");
    drop_set(&cluster, &database).await;
}

/// review H3: a `_repl_log` row whose body is not a logged body (a hand edit,
/// a corrupt restore) is never replayed as an empty body. :28732 misses 4 and 5
/// while stopped, and 5 on :28731 is then mangled. Catch-up sends 4, fails on 5
/// naming the lsn, and :28732 stays `lagging` at 4 with no `_repl_log:5` row:
/// no copy reports a position whose data change never happened.
#[tokio::test]
async fn a_malformed_logged_body_fails_the_catch_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 4, 5).await;
        // The late transport failure marks the copy `lagging` on its own task;
        // mark it here so the catch-up below surely picks the copy.
        writer
            .force_lagging(&set_id, B.0)
            .await
            .expect("mark lagging");
        // The field is typed `object`, so the mangled body is an object that
        // is not a logged body (its statements are not a list).
        raw(
            &cluster,
            A.0,
            A.1,
            NS,
            &database,
            "UPDATE _repl_log:5 SET body = { statements: \"garbage\", params: {} };",
        )
        .await
        .expect("a stored body can be mangled by hand");
    }
    wait_port(28732);
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("a mangled body must fail the catch-up, not replay as empty");
    let text = format!("{err:#}");
    assert!(text.contains("lsn 5"), "{text}");
    assert_eq!(
        applied(&cluster, B, &database).await,
        4,
        ":28732 took the good entry before it and stopped at 5"
    );
    assert_eq!(
        log_of(&cluster, B, &database).await,
        vec![1, 2, 3, 4],
        ":28732 wrote a row for the mangled entry"
    );
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    let row = log_row(&cluster, A, &database, 5).await;
    assert!(row.contains("garbage"), ":28731's row was rewritten: {row}");
    drop_set(&cluster, &database).await;
}

/// Two catch-ups on the same set: the read log keeps only the latest job's
/// ranges. Previous jobs are dropped so the log cannot grow with every catch-up.
#[tokio::test]
async fn catch_up_read_log_does_not_grow() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 4, 5).await;
    }
    wait_port(28732);
    writer.catch_up(&set_id).await.expect("catch-up");
    assert_eq!(
        writer.catch_up_reads(&set_id).await,
        vec![(4, 5)],
        "first job"
    );
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 6, 8).await;
    }
    wait_port(28732);
    writer.catch_up(&set_id).await.expect("catch-up");
    assert_eq!(
        writer.catch_up_reads(&set_id).await,
        vec![(6, 8)],
        "previous catch-up ranges must be dropped"
    );
    same_copies(&cluster, &set_id, &database, 8).await;
    drop_set(&cluster, &database).await;
}

/// Wiped log kept: :28732 loses this set's database while the log still
/// starts at 1. The next write gets `gap at 0` from it, and it comes back by
/// replay from 1, without a snapshot. A plain set has no owner schema; the
/// layout-shard case is `wiped_log_kept_on_a_layout_shard` in `layout_live`.
///
/// The test removes the set's database on :28732, not the node's volume: the
/// volume also holds the dev fixture wiki's shards.
#[tokio::test]
async fn wiped_log_kept() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 5).await;
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    write_n(&writer, &set_id, 6, 6).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while applied(&cluster, B, &database).await < 6
        || state(&cluster, &set_id, B.0).await != "in_sync"
    {
        assert!(
            Instant::now() < deadline,
            ":28732 did not come back from its `gap` alone"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let reads = writer.catch_up_reads(&set_id).await;
    assert_eq!(
        reads.first().map(|(from, _)| *from),
        Some(1),
        "replay from 1: {reads:?}"
    );
    same_copies(&cluster, &set_id, &database, 6).await;
    assert_eq!(
        cluster.snapshots(),
        0,
        "a log that starts at 1 is replayed, not snapshotted"
    );
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// recover.md step 2: snapshot.
// ---------------------------------------------------------------------------

async fn fence_of(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> i64 {
    let database = live(cluster, node, database).await;
    let text = raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT VALUE applied_fence FROM ONLY _repl:state;",
    )
    .await
    .unwrap_or_default();
    text.trim()
        .trim_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(0)
}

/// The copies agree with each other: same `(applied_lsn, applied_fence)`, same
/// log rows, same data. The log need not start at 1 any more.
async fn copies_agree(cluster: &Cluster, set_id: &str, database: &str, head: i64) {
    assert_eq!(applied(cluster, A, database).await, head, ":28731 position");
    assert_eq!(applied(cluster, B, database).await, head, ":28732 position");
    assert_eq!(
        fence_of(cluster, A, database).await,
        fence_of(cluster, B, database).await,
        "applied_fence differs"
    );
    let log_a = log_ids(
        cluster,
        A.0,
        A.1,
        NS,
        &live(cluster, A.0, database).await,
        1,
        head + 10,
    )
    .await
    .unwrap();
    let log_b = log_ids(
        cluster,
        B.0,
        B.1,
        NS,
        &live(cluster, B.0, database).await,
        1,
        head + 10,
    )
    .await
    .unwrap();
    assert_eq!(log_a, log_b, "logs differ");
    assert_eq!(log_a.last().copied(), Some(head));
    assert_eq!(
        rows(cluster, A, database).await,
        rows(cluster, B, database).await,
        "rows differ"
    );
    assert_eq!(state(cluster, set_id, B.0).await, "in_sync");
    assert_eq!(cluster.health(set_id).await.unwrap(), Health::Green);
}

/// Both copies hold 1..=10. :28731's log is trimmed through 5 (retention is
/// step 9, so the test deletes the range itself), and :28732 loses the set's
/// database. Replay cannot start at 1 any more.
async fn trimmed_and_wiped(cluster: &Cluster, writer: &Writer, set_id: &str, database: &str) {
    write_n(writer, set_id, 1, 10).await;
    // `ack` 1 returns on the fastest copy: wait until :28731 holds 10 too.
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(cluster, A, database).await < 10 {
        assert!(Instant::now() < deadline, ":28731 never reached 10");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    raw(cluster, A.0, A.1, NS, database, "DELETE _repl_log:..=5;")
        .await
        .unwrap();
    let kept = log_ids(cluster, A.0, A.1, NS, database, 1, 20)
        .await
        .unwrap();
    assert_eq!(kept, (6..=10).collect::<Vec<_>>(), "trimmed log");
    remove_database(cluster, B.0, B.1, NS, database)
        .await
        .unwrap();
}

async fn until_in_sync(cluster: &Cluster, set_id: &str, database: &str, head: i64) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while applied(cluster, B, database).await < head
        || state(cluster, set_id, B.0).await != "in_sync"
    {
        assert!(
            Instant::now() < deadline,
            ":28732 did not come back to {head}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Stale source position: :28732 is behind one entry, :28731 holds it, but
/// that log row is trimmed and the writer's memory of :28731 is still at the
/// previous lsn. Catch-up must snapshot at once, not wait 8 s for an in-flight
/// row that is already gone.
#[tokio::test]
async fn catch_up_snapshots_when_source_applied_is_stale() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 9).await;
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 10, 10).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while applied(&cluster, A, &database).await < 10 {
            assert!(Instant::now() < deadline, ":28731 never reached 10");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        raw(&cluster, A.0, A.1, NS, &database, "DELETE _repl_log:10;")
            .await
            .unwrap();
        let kept = log_ids(&cluster, A.0, A.1, NS, &database, 1, 20)
            .await
            .unwrap();
        assert_eq!(kept, (1..=9).collect::<Vec<_>>(), "entry 10 must be gone");
        assert_eq!(applied(&cluster, A, &database).await, 10);
        writer.stale_applied(&set_id, A.0, 9).await;
        writer
            .force_lagging(&set_id, B.0)
            .await
            .expect("mark lagging");
    }
    wait_port(28732);
    let started = Instant::now();
    writer
        .catch_up(&set_id)
        .await
        .expect("must snapshot, not wait out SOURCE_WAIT");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(8),
        "waited for a trimmed entry as if it were in flight: {elapsed:?}"
    );
    assert_eq!(
        cluster.snapshots(),
        1,
        "stale source_applied skipped snapshot"
    );
    until_in_sync(&cluster, &set_id, &database, 10).await;
    assert_eq!(applied(&cluster, A, &database).await, 10);
    assert_eq!(
        rows(&cluster, A, &database).await,
        rows(&cluster, B, &database).await,
        "rows differ"
    );
    drop_set(&cluster, &database).await;
}

/// Wiped trimmed: :28732 is wiped after :28731's log was trimmed. The next
/// write's `gap` starts catch-up, which finds the entries gone and rebuilds
/// :28732 by snapshot from :28731, then catches up. The copies end with the
/// same `(applied_lsn, applied_fence)`, log, and rows.
#[tokio::test]
async fn wiped_trimmed() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    write_n(&writer, &set_id, 11, 11).await;
    until_in_sync(&cluster, &set_id, &database, 11).await;
    assert_eq!(cluster.snapshots(), 1, "exactly one snapshot");
    copies_agree(&cluster, &set_id, &database, 11).await;
    drop_set(&cluster, &database).await;
}

/// scale-audit M2F: `REPL_IMPORT_PASS` reaches the snapshot's `DEFINE USER`
/// as an escaped SurrealQL string. A password with `'` and `\` is defined
/// with exactly the configured value (the import signs in with it), and the
/// import user then signs in over the namespace sign-in and reads the rebuilt
/// copy. Before the fix the quote was doubled, which is not an escape in 2.x:
/// the recreate was a parse error and the rebuild failed.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_snapshot_rebuilds_with_a_quoted_import_password() {
    let _guard = lock();
    // An earlier test may have restarted :28732; it must answer the rebuild.
    wait_port(28732);
    let pass = "p'w\\d";
    // A user of this test's own: the definition is `IF NOT EXISTS`, and the
    // suite's other snapshots define `_repl_import` with the default password.
    let user = format!("_repl_import_{}", uuid_ish());
    let mut cfg = config();
    cfg.import_user = user.clone();
    cfg.import_pass = pass.to_string();
    let cluster = cluster_with(cfg).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging so catch-up will start");
    writer
        .catch_up(&set_id)
        .await
        .expect("the rebuild defines the import user with the configured password");
    assert_eq!(cluster.snapshots(), 1, "exactly one snapshot");
    until_in_sync(&cluster, &set_id, &database, 10).await;
    copies_agree(&cluster, &set_id, &database, 10).await;
    // The import user is defined on :28732 with exactly that password: it
    // signs in by the namespace sign-in and reads the rebuilt copy.
    let rebuilt = live(&cluster, B.0, &database).await;
    let db = surrealdb::Surreal::new::<surrealdb::engine::remote::ws::Ws>((
        "127.0.0.1:28732",
        surrealdb::opt::Config::new(),
    ))
    .await
    .expect("import user: dial :28732");
    db.signin(surrealdb::opt::auth::Namespace {
        namespace: NS,
        username: user.as_str(),
        password: pass,
    })
    .await
    .expect("the import user is defined with the configured password (scale-audit M2F)");
    db.use_ns(NS).await.expect("import user: ns");
    db.use_db(&rebuilt).await.expect("import user: db");
    // The last body of each of the seven rows `doc` writes over 1..=10.
    let mut read = db
        .query("SELECT VALUE n FROM item ORDER BY n;")
        .await
        .expect("import user: the read was sent");
    let rows: Vec<i64> = read.take(0).unwrap();
    assert_eq!(
        rows,
        vec![4, 5, 6, 7, 8, 9, 10],
        "import user reads the rebuilt copy"
    );
    drop_set(&cluster, &database).await;
}

/// Wiped trimmed, but the only other copy is `refused`: catch-up must not
/// snapshot from it.
#[tokio::test]
async fn snapshot_does_not_use_a_refused_source() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    writer.force_refused(&set_id, A.0).await;
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging so catch-up will start");
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("a refused copy must not be a snapshot source");
    assert!(
        format!("{err:#}").contains("no other copy to catch up from"),
        "{err:#}"
    );
    assert_eq!(cluster.snapshots(), 0, "snapshotted from a refused copy");
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    drop_set(&cluster, &database).await;
}

/// Fuzzy export: the snapshot is held after it read `L0`, and 20 more writes
/// land on :28731 before the export runs, so the export holds effects past
/// `L0`. After catch-up from `L0` both copies have the same rows and log.
#[tokio::test]
async fn fuzzy_export() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    cluster.hold_snapshots(true);
    write_n(&writer, &set_id, 11, 11).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while cluster.snapshots_waiting() == 0 {
        assert!(Instant::now() < deadline, "the snapshot never read L0");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let l0 = applied(&cluster, A, &database).await;
    write_n(&writer, &set_id, 12, 31).await;
    assert!(
        applied(&cluster, A, &database).await > l0,
        ":28731 moved past L0 during the export"
    );
    cluster.hold_snapshots(false);
    until_in_sync(&cluster, &set_id, &database, 31).await;
    assert_eq!(cluster.snapshots(), 1, "exactly one snapshot");
    copies_agree(&cluster, &set_id, &database, 31).await;
    drop_set(&cluster, &database).await;
}

/// Build cap: three sets need a snapshot into :28732 at once. Two run; the
/// third waits for a slot. Never more than two at a time, and all three end
/// in sync.
#[tokio::test]
async fn build_cap() {
    let _guard = lock();
    let cluster = cluster().await;
    let mut sets = Vec::new();
    for _ in 0..3 {
        let (set_id, database) = plain_set(&cluster, 1).await;
        let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
        trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
        sets.push((set_id, database, writer));
    }
    cluster.hold_snapshots(true);
    for (set_id, _, writer) in &sets {
        write_n(writer, set_id, 11, 11).await;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while cluster.snapshots_waiting() < 2 {
        assert!(Instant::now() < deadline, "two snapshots never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(cluster.builds_running(B.0), 2, "two snapshots run");
    assert_eq!(cluster.snapshots_waiting(), 2, "the third waits for a slot");
    assert_eq!(cluster.snapshots(), 2, "the third has not started");
    cluster.hold_snapshots(false);
    for (set_id, database, _) in &sets {
        until_in_sync(&cluster, set_id, database, 11).await;
        copies_agree(&cluster, set_id, database, 11).await;
    }
    assert_eq!(cluster.snapshots(), 3);
    assert_eq!(cluster.builds_peak(B.0), 2, "never more than two at once");
    for (_, database, _) in &sets {
        drop_set(&cluster, database).await;
    }
}

// ---------------------------------------------------------------------------
// divergence.md step 1: snapshot stages. Step 2: detect.
// ---------------------------------------------------------------------------

async fn wait_stage(cluster: &Cluster, stage: SnapshotStage) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while cluster.snapshot_stage() != Some(stage) {
        assert!(
            Instant::now() < deadline,
            "snapshot did not stop at {stage:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn state_number(
    cluster: &Cluster,
    (node, url): (&str, &str),
    database: &str,
    field: &str,
) -> i64 {
    let database = live(cluster, node, database).await;
    let text = raw(
        cluster,
        node,
        url,
        NS,
        &database,
        &format!("SELECT VALUE {field} FROM ONLY _repl:state;"),
    )
    .await
    .unwrap_or_default();
    text.trim()
        .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
        .parse()
        .unwrap_or(0)
}

/// The database a rebuild of this copy is filling: a name built for it that
/// the copy does not serve yet. A name no database has when nothing is built.
async fn shadow(cluster: &Cluster, database: &str, (node, url): (&str, &str)) -> String {
    let live = live(cluster, node, database).await;
    built_databases(cluster, node, url, NS, database)
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|name| *name != live)
        .unwrap_or_else(|| format!("{database}__{node}__unbuilt"))
}

/// Every database a rebuild made for this copy.
async fn remove_built(cluster: &Cluster, database: &str, (node, url): (&str, &str)) {
    for name in built_databases(cluster, node, url, NS, database)
        .await
        .unwrap_or_default()
    {
        let _ = remove_database(cluster, node, url, NS, &name).await;
    }
}

/// No imported rows: the item table and the log are absent or empty.

/// The database being built, before the switch. The live copy still serves
/// its own name through this stage.
async fn not_imported(cluster: &Cluster, database: &str) {
    let building = shadow(cluster, database, B).await;
    let items = raw(cluster, B.0, B.1, NS, &building, "SELECT * FROM item;")
        .await
        .unwrap_or_default();
    assert!(
        items.is_empty() || !items.contains("item:"),
        "the new database was imported: {items}"
    );
    let log = log_ids(cluster, B.0, B.1, NS, &building, 1, 1000)
        .await
        .unwrap_or_default();
    assert!(log.is_empty(), "the new database log was imported: {log:?}");
}

/// L0 before export. The pair read at `l0` is what the state write stores,
/// and the export exists before the target is recreated.
#[tokio::test]
async fn l0_before_export() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let task = tokio::spawn({
        let writer = std::sync::Arc::clone(&writer);
        let set_id = set_id.clone();
        async move { writer.catch_up(&set_id).await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    let l0 = applied(&cluster, A, &database).await;
    let l0_fence = state_number(&cluster, A, &database, "applied_fence").await;
    not_imported(&cluster, &database).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    wait_stage(&cluster, SnapshotStage::Export).await;
    assert!(cluster.snapshot_dump() > 0, "the export is empty");
    not_imported(&cluster, &database).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::State));
    wait_stage(&cluster, SnapshotStage::State).await;
    assert_eq!(applied(&cluster, B, &database).await, l0, "state lsn");
    assert_eq!(
        state_number(&cluster, B, &database, "applied_fence").await,
        l0_fence,
        "state fence"
    );
    assert_eq!(
        state_number(&cluster, B, &database, "fence").await,
        writer.fence(),
        "writer fence"
    );
    cluster.hold_snapshot_at(None);
    task.await.unwrap().expect("catch-up");
    until_in_sync(&cluster, &set_id, &database, l0).await;
    drop_set(&cluster, &database).await;
}

/// Empty database. After the new database is created and before import it has
/// no rows and no log. The source still has its rows. The live copy is not
/// removed.
#[tokio::test]
async fn empty_database() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    let source_rows = rows(&cluster, A, &database).await;
    assert!(!source_rows.is_empty(), "the source has no rows");
    cluster.hold_snapshot_at(Some(SnapshotStage::Empty));
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let task = tokio::spawn({
        let writer = std::sync::Arc::clone(&writer);
        let set_id = set_id.clone();
        async move { writer.catch_up(&set_id).await }
    });
    wait_stage(&cluster, SnapshotStage::Empty).await;
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &shadow(&cluster, &database, B).await,
        "INFO FOR DB;",
    )
    .await
    .expect("the new database exists");
    not_imported(&cluster, &database).await;
    assert_eq!(
        rows(&cluster, A, &database).await,
        source_rows,
        "the source lost rows"
    );
    cluster.hold_snapshot_at(None);
    task.await.unwrap().expect("import runs");
    until_in_sync(&cluster, &set_id, &database, 10).await;
    copies_agree(&cluster, &set_id, &database, 10).await;
    drop_set(&cluster, &database).await;
}

/// scale-audit M16: a source that dies mid-export must fail the rebuild. The
/// dump would be a prefix of the export; the import of it would succeed, and
/// the copy would be switched in at `L0` without the rows of the export's
/// tail. The fault ends the export after its first bytes: the rebuild fails
/// before the target is recreated, the copy keeps its database, and the
/// rebuild succeeds once the source answers whole again.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_truncated_export_fails_the_rebuild() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::TruncateExport));
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    // A job the 1 s probe started first is waited for, not reported, so the
    // error is checked when this call made it and the state either way.
    if let Err(err) = writer.catch_up(&set_id).await {
        let text = format!("{err:#}");
        assert!(
            text.contains("snapshot export") && text.contains("truncat"),
            "{text}"
        );
    }
    assert_eq!(
        cluster.live_database(B.0, &database).await,
        database,
        "the copy was switched in from a truncated export"
    );
    assert!(
        built_databases(&cluster, B.0, B.1, NS, &database)
            .await
            .unwrap_or_default()
            .is_empty(),
        "a database was built from the truncated export"
    );
    assert_eq!(
        applied(&cluster, B, &database).await,
        0,
        ":28732 was filled"
    );
    assert_ne!(
        state(&cluster, &set_id, B.0).await,
        "in_sync",
        "the copy came in sync from a truncated export"
    );
    cluster.set_fault(&set_id, B.0, None);
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging again");
    writer
        .catch_up(&set_id)
        .await
        .expect("the rebuild succeeds against a whole export");
    until_in_sync(&cluster, &set_id, &database, 10).await;
    copies_agree(&cluster, &set_id, &database, 10).await;
    drop_set(&cluster, &database).await;
}

/// A holder that has lost the lease cannot publish a new database name.
/// The copy keeps serving the database it already has. The holder that owns
/// the fence can publish.
#[tokio::test]
async fn a_lost_lease_does_not_switch_the_database() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let fence = writer.fence();
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    let other = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let switched = cluster
        .switch_copy_database(&set_id, B.0, "not-published", "w", fence)
        .await
        .unwrap();
    assert!(!switched, "the old fence published a database");
    assert_eq!(cluster.live_database(B.0, &database).await, database);
    let built = built_database(&database, B.0, &database, other.fence());
    let switched = cluster
        .switch_copy_database(&set_id, B.0, &built, "w2", other.fence())
        .await
        .unwrap();
    assert!(switched, "the holder could not publish");
    assert_eq!(cluster.live_database(B.0, &database).await, built);
    drop(other);
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// A writer that lost the lease rebuilds a copy the new holder already
/// rebuilt. Its build is named under its own, older fence, so it never
/// removes the database the new holder switched to: the switch fails, and
/// :28732 keeps serving the new holder's rows.
#[tokio::test]
async fn a_stale_rebuild_does_not_remove_the_new_database() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let stale = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &stale, &set_id, &database).await;
    stale.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    // The claim snapshots :28732 from :28731 into a database named under its fence.
    let holder = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 10).await;
    let served = live(&cluster, B.0, &database).await;
    assert_eq!(
        served,
        built_database(&database, B.0, &database, holder.fence()),
        "the new holder's build is not named under its fence"
    );
    let before = rows(&cluster, B, &database).await;
    assert!(!before.is_empty(), "the new holder's database has no rows");

    // The old writer still believes :28732 serves the set's own name.
    let shots = cluster.snapshots();
    stale
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let result = stale.catch_up(&set_id).await;
    assert!(
        result.is_err(),
        "a writer without the lease finished a rebuild"
    );
    assert!(
        cluster.snapshots() > shots,
        "the old writer never reached its snapshot"
    );
    assert_eq!(live(&cluster, B.0, &database).await, served);
    assert_eq!(rows(&cluster, B, &database).await, before);
    assert_eq!(applied(&cluster, B, &database).await, 10);
    let names = built_databases(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    assert_eq!(names, vec![served], "the old writer left its build behind");
    drop(holder);
    drop(stale);
    drop_set(&cluster, &database).await;
}

/// State is L0. Writes land on the source after `L0` is read. At the state
/// stop the target is still that pair, and the source is already past it.
#[tokio::test]
async fn state_is_l0() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let task = tokio::spawn({
        let writer = std::sync::Arc::clone(&writer);
        let set_id = set_id.clone();
        async move { writer.catch_up(&set_id).await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    let l0 = applied(&cluster, A, &database).await;
    let l0_fence = state_number(&cluster, A, &database, "applied_fence").await;
    write_n(&writer, &set_id, l0 + 1, l0 + 20).await;
    assert!(
        applied(&cluster, A, &database).await > l0,
        "the source did not move past L0"
    );
    cluster.hold_snapshot_at(Some(SnapshotStage::State));
    wait_stage(&cluster, SnapshotStage::State).await;
    assert_eq!(applied(&cluster, B, &database).await, l0);
    assert_eq!(
        state_number(&cluster, B, &database, "applied_fence").await,
        l0_fence
    );
    assert_eq!(
        state_number(&cluster, B, &database, "fence").await,
        writer.fence()
    );
    assert!(applied(&cluster, A, &database).await > l0);
    let head = applied(&cluster, A, &database).await;
    cluster.hold_snapshot_at(None);
    task.await.unwrap().expect("catch-up");
    until_in_sync(&cluster, &set_id, &database, head).await;
    copies_agree(&cluster, &set_id, &database, head).await;
    drop_set(&cluster, &database).await;
}

/// Source too low. The writer still remembers the source ahead of the entry
/// the copy needs, but the source's real `applied_lsn` is below it. The
/// snapshot fails before `REMOVE DATABASE`.
#[tokio::test]
async fn source_too_low() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 10).await;
    // Ack is 1, so the last body can still be in flight on :28732 when the
    // write returns. Wait for it before the log is trimmed.
    let deadline = Instant::now() + Duration::from_secs(5);
    while applied(&cluster, B, &database).await < 10 {
        assert!(Instant::now() < deadline, ":28732 did not apply 10");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let kept = rows(&cluster, B, &database).await;
    let fence3 = log_fence_of(&cluster, A, &database, 3).await;
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &database,
        &format!("DELETE _repl_log:4..=10; UPDATE _repl:state SET applied_lsn = 3, applied_fence = {fence3};"),
    )
    .await
    .unwrap();
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "DELETE _repl_log:5..=10; UPDATE _repl:state SET applied_lsn = 4;",
    )
    .await
    .unwrap();
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("a source below the needed entry must not rebuild");
    assert!(
        format!("{err:#}").contains("below the needed entry"),
        "{err:#}"
    );
    assert_eq!(
        cluster.snapshots(),
        0,
        "a refused snapshot counted as finished"
    );
    assert_eq!(
        rows(&cluster, B, &database).await,
        kept,
        "the target changed"
    );
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    drop_set(&cluster, &database).await;
}

/// Catch-up from L0. After the state write, range reads start at `L0 + 1`.
/// None of them starts at 1.
#[tokio::test]
async fn catch_up_from_l0() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let task = tokio::spawn({
        let writer = std::sync::Arc::clone(&writer);
        let set_id = set_id.clone();
        async move { writer.catch_up(&set_id).await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    let l0 = applied(&cluster, A, &database).await;
    write_n(&writer, &set_id, l0 + 1, l0 + 5).await;
    let before = writer.catch_up_reads(&set_id).await.len();
    cluster.hold_snapshot_at(None);
    let head = l0 + 5;
    task.await.unwrap().expect("catch-up");
    until_in_sync(&cluster, &set_id, &database, head).await;
    let reads = writer.catch_up_reads(&set_id).await;
    let fresh = &reads[before..];
    assert!(!fresh.is_empty(), "no catch-up read after L0: {reads:?}");
    assert!(
        fresh.iter().all(|(from, _)| *from >= l0 + 1),
        "a read starts below L0 + 1: {fresh:?}"
    );
    assert!(
        fresh.iter().all(|(from, _)| *from != 1),
        "a read starts at 1: {fresh:?}"
    );
    drop_set(&cluster, &database).await;
}

/// Behind is catch-up. The shorter log has the same fence at every shared
/// lsn, so the gap is replayed and no snapshot runs.
#[tokio::test]
async fn behind_is_catch_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 5).await;
    let fence3 = log_fence_of(&cluster, A, &database, 3).await;
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &format!("DELETE _repl_log:4..=5; UPDATE _repl:state SET applied_lsn = 3, applied_fence = {fence3};"),
    )
    .await
    .unwrap();
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    writer.catch_up(&set_id).await.expect("replay");
    assert_eq!(cluster.snapshots(), 0, "a prefix was snapshotted");
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4, 5]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4, 5]);
    drop_set(&cluster, &database).await;
}

/// Common point. :28732 holds 1..=5 and the fence differs at lsn 4, so the
/// common point is 3. While the rebuild is held, that copy is `failed` and
/// the reference log stays 1..=4. Releasing the snapshot rebuilds it.
#[tokio::test]
async fn common_point() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:4 SET fence = 0;
         UPSERT _repl_log:5 CONTENT { fence: 0, tag: 't', body: { statements: [] }, at: time::now() };
         UPDATE _repl:state SET applied_lsn = 5, applied_fence = 0;",
    )
    .await
    .unwrap();
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        async move { cluster.claim(&set_id, "w2").await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    assert_eq!(state(&cluster, &set_id, B.0).await, "failed");
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(applied(&cluster, A, &database).await, 4);
    cluster.hold_snapshot_at(None);
    let next = claim.await.unwrap().unwrap().unwrap();
    assert_eq!(
        next.common_point(&set_id, B.0).await,
        Some(3),
        "common point"
    );
    // Rebuilt after the claim returns (review M6, D10).
    until_in_sync(&cluster, &set_id, &database, 4).await;
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// divergence.md step 3: rebuild a plain extra tail. A shard stays failed.
// ---------------------------------------------------------------------------

/// `docker pause` for the life of the value, `docker unpause` on drop.
struct Paused(String);

impl Paused {
    fn search_0() -> Self {
        Self::service("surreal-search-0")
    }

    fn search_1() -> Self {
        Self::service("surreal-search-1")
    }

    fn service(service: &str) -> Self {
        let id = service_id(service);
        let out = docker(&["pause", &id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Self(id)
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        let _ = docker(&["unpause", &self.0]);
    }
}

struct Rec {
    lost: AtomicUsize,
    rebuilds: AtomicUsize,
    tags: Mutex<Vec<Vec<String>>>,
    /// The items each `lost` call received beside its tags (scale-audit M22).
    items: Mutex<Vec<Vec<String>>>,
}

impl Owner for Rec {
    fn rebuild<'a>(&'a self, _set: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        self.rebuilds.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(()) })
    }

    fn lost<'a>(
        &'a self,
        _set: &'a str,
        tags: &'a [String],
        items: &'a [String],
    ) -> BoxFut<'a, anyhow::Result<()>> {
        self.lost.fetch_add(1, Ordering::Relaxed);
        self.tags.lock().unwrap().push(tags.to_vec());
        self.items.lock().unwrap().push(items.to_vec());
        Box::pin(async { Ok(()) })
    }
}

async fn shard_set(cluster: &Cluster) -> (String, String) {
    let db_id = format!("d{}", uuid_ish());
    let set_id = format!("{db_id}:1:0");
    let database = format!("recover_{}", uuid_ish());
    cluster
        .upsert_layout(&LayoutRow {
            db_id: db_id.clone(),
            commit_set: format!("{db_id}:commit"),
            epoch: 1,
            shard_count: 1,
            shard_count_next: None,
            replica_count: 2,
            shard_ack: 1,
        })
        .await
        .unwrap();
    for ((node, url), zone) in [A, B].into_iter().zip(["z1", "z2"]) {
        cluster
            .upsert_node(node, "search", url, zone, 1, "up")
            .await
            .unwrap();
    }
    cluster
        .upsert_set(&SetRow {
            set_id: set_id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 2,
            ack: 1,
            lease: format!("writer:{set_id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B] {
        cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&set_id).await.unwrap();
    (set_id, database)
}

/// Extra row gone. :28732 holds a row and a log entry the reference does not.
/// Before the claim it serves that row to readers (review M9: allowed). At `empty` the new database has neither, and the live copy still serves
/// the extra row. At `state` the copy has switched to the reference's `L0`.
/// After release the extra row is on neither.
#[tokio::test]
async fn extra_row_gone() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:4 SET fence = 0;
         UPSERT _repl_log:5 CONTENT { fence: 0, tag: 't', body: { statements: [] }, at: time::now() };
         UPDATE _repl:state SET applied_lsn = 5, applied_fence = 0;
         UPSERT item:extra CONTENT { n: 99 };",
    )
    .await
    .unwrap();
    // review M9 / D12: until the next writer claims, :28732 is a read target
    // (`in_sync`) that serves a row no ack covered. A reader may see it; the
    // claim discards it, and `lost` re-runs its job on a commit set.
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert!(rows(&cluster, B, &database).await.contains("extra"));
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        async move { cluster.claim(&set_id, "w2").await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    let l0 = state_number(&cluster, A, &database, "applied_lsn").await;
    let l0_fence = state_number(&cluster, A, &database, "applied_fence").await;
    let writer_fence = stored_fence(&cluster, A, &database).await;
    let reference_rows = rows(&cluster, A, &database).await;
    let extra = rows(&cluster, B, &database).await;
    assert!(
        extra.contains("extra"),
        "the extra row was already gone: {extra}"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    cluster.hold_snapshot_at(Some(SnapshotStage::Empty));
    wait_stage(&cluster, SnapshotStage::Empty).await;
    not_imported(&cluster, &database).await;
    assert!(
        log_of(&cluster, B, &database).await.contains(&5),
        "the live copy was removed before the switch"
    );
    assert_eq!(applied(&cluster, A, &database).await, l0);
    assert_eq!(rows(&cluster, A, &database).await, reference_rows);
    cluster.hold_snapshot_at(Some(SnapshotStage::State));
    wait_stage(&cluster, SnapshotStage::State).await;
    assert_eq!(
        state_number(&cluster, B, &database, "applied_lsn").await,
        l0
    );
    assert_eq!(
        state_number(&cluster, B, &database, "applied_fence").await,
        l0_fence
    );
    assert_eq!(stored_fence(&cluster, B, &database).await, writer_fence);
    cluster.hold_snapshot_at(None);
    claim.await.unwrap().unwrap().unwrap();
    // The rebuild ends after the claim returns (review M6, D10).
    until_in_sync(&cluster, &set_id, &database, l0).await;
    same_copies(&cluster, &set_id, &database, l0).await;
    assert!(!rows(&cluster, A, &database).await.contains("extra"));
    assert!(!rows(&cluster, B, &database).await.contains("extra"));
    assert_eq!(cluster.snapshots(), 1);
    drop_set(&cluster, &database).await;
}

/// Divergent. An entry committed only on :28732, under the old fence. The
/// takeover's write waits for ack. Resuming :28732 answers `divergent`, the
/// snapshot rebuilds it, and the write returns that lsn. The owner is not
/// called (divergence.md step 4, plain owner). The reference does not move
/// back. One snapshot.
#[tokio::test]
async fn divergent_write_rebuilds() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    let old_fence = log_fence_of(&cluster, A, &database, 3).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &format!(
            "UPSERT _repl_log:4 CONTENT {{ fence: {old_fence}, tag: 't', body: {{ statements: [] }}, at: time::now() }};
             UPDATE _repl:state SET applied_lsn = 4, applied_fence = {old_fence};
             UPSERT item:onlyb CONTENT {{ n: 1 }};"
        ),
    )
    .await
    .unwrap();
    let _paused = Paused::search_1();
    let mut next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let hooks = Arc::new(Rec {
        lost: AtomicUsize::new(0),
        rebuilds: AtomicUsize::new(0),
        tags: Mutex::new(Vec::new()),
        items: Mutex::new(Vec::new()),
    });
    next.set_owner(Arc::clone(&hooks) as Arc<dyn Owner>);
    let next = Arc::new(next);
    let write = tokio::spawn({
        let next = Arc::clone(&next);
        let set_id = set_id.clone();
        async move { next.write(&set_id, doc(4), "t").await }
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    while applied(&cluster, A, &database).await < 4 {
        assert!(
            Instant::now() < deadline,
            "the write did not land on :28731"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let floor = applied(&cluster, A, &database).await;
    drop(_paused);
    assert_eq!(write.await.unwrap().unwrap(), 4);
    assert!(
        applied(&cluster, A, &database).await >= floor,
        "the reference moved back"
    );
    assert_eq!(cluster.snapshots(), 1);
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0, "lost was called");
    assert_eq!(
        hooks.rebuilds.load(Ordering::Relaxed),
        0,
        "rebuild was called"
    );
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    same_copies(&cluster, &set_id, &database, 4).await;
    assert!(!rows(&cluster, B, &database).await.contains("onlyb"));
    drop_set(&cluster, &database).await;
}

/// Not a shard. A layout shard with a divergent tip stays `failed`. No
/// snapshot runs, and the other copy is not emptied.
#[tokio::test]
async fn a_shard_is_not_snapshotted() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = shard_set(&cluster).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:4 SET fence = 0; UPDATE _repl:state SET applied_fence = 0;",
    )
    .await
    .unwrap();
    let kept = rows(&cluster, A, &database).await;
    cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    assert_eq!(state(&cluster, &set_id, B.0).await, "failed");
    assert_eq!(cluster.snapshots(), 0, "a layout shard was snapshotted");
    assert_eq!(rows(&cluster, A, &database).await, kept);
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_fence_of(&cluster, B, &database, 4).await, 0);
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// divergence.md step 4: a commit set reports the extra tail before remove.
// ---------------------------------------------------------------------------

async fn commit_set(cluster: &Cluster, ack: i32) -> (String, String) {
    let db_id = format!("d{}", uuid_ish());
    let set_id = format!("{db_id}:commit");
    let database = format!("recover_{}", uuid_ish());
    cluster
        .upsert_layout(&LayoutRow {
            db_id: db_id.clone(),
            commit_set: set_id.clone(),
            epoch: 1,
            shard_count: 1,
            shard_count_next: None,
            replica_count: 2,
            shard_ack: 1,
        })
        .await
        .unwrap();
    for ((node, url), zone) in [A, B].into_iter().zip(["z1", "z2"]) {
        cluster
            .upsert_node(node, "search", url, zone, 1, "up")
            .await
            .unwrap();
    }
    cluster
        .upsert_set(&SetRow {
            set_id: set_id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 2,
            ack,
            lease: format!("writer:{set_id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B] {
        cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&set_id).await.unwrap();
    (set_id, database)
}

fn recording() -> Arc<Rec> {
    Arc::new(Rec {
        lost: AtomicUsize::new(0),
        rebuilds: AtomicUsize::new(0),
        tags: Mutex::new(Vec::new()),
        items: Mutex::new(Vec::new()),
    })
}

async fn log_tag(cluster: &Cluster, (node, url): (&str, &str), database: &str, lsn: i64) -> String {
    let database = live(cluster, node, database).await;
    raw(
        cluster,
        node,
        url,
        NS,
        &database,
        &format!("SELECT VALUE tag FROM ONLY _repl_log:{lsn};"),
    )
    .await
    .unwrap_or_default()
}

/// Lost before remove. The extra tail is one tagged entry. At `export` that
/// tag has been reported and the entry is still on :28732. After the snapshot
/// the tag is on neither copy.
#[tokio::test]
async fn lost_before_remove() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = commit_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:4 SET fence = 0, tag = 'kept';
         UPDATE _repl:state SET applied_fence = 0;",
    )
    .await
    .unwrap();
    let hooks = recording();
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        let owner = Arc::clone(&hooks) as Arc<dyn Owner>;
        async move { cluster.claim_with(&set_id, "w2", Some(owner)).await }
    });
    wait_stage(&cluster, SnapshotStage::Export).await;
    assert_eq!(
        hooks.lost.load(Ordering::Relaxed),
        1,
        "lost was not called once"
    );
    assert_eq!(
        hooks.tags.lock().unwrap().clone(),
        vec![vec!["kept".to_string()]]
    );
    assert_eq!(hooks.rebuilds.load(Ordering::Relaxed), 0);
    assert!(
        log_tag(&cluster, B, &database, 4).await.contains("kept"),
        "the extra entry was removed before lost"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    cluster.hold_snapshot_at(None);
    claim.await.unwrap().unwrap().unwrap();
    // The divergent copy is rebuilt after the claim returns (review M6, D10).
    until_in_sync(&cluster, &set_id, &database, 4).await;
    same_copies(&cluster, &set_id, &database, 4).await;
    assert!(!log_tag(&cluster, A, &database, 4).await.contains("kept"));
    assert!(!log_tag(&cluster, B, &database, 4).await.contains("kept"));
    drop_set(&cluster, &database).await;
}

/// review M1: both copies' logs are trimmed through 5, and :28732's entry 8
/// is under another fence. The common point is found walking down from the
/// tip, at 7, not at 0 as when it walked up from lsn 1 into the trimmed
/// range: `lost` receives only the extra entry's tag, not every tag :28732
/// still holds.
#[tokio::test]
async fn the_common_point_of_a_trimmed_log() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = commit_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 8).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    for (node, url) in [A, B] {
        raw(&cluster, node, url, NS, &database, "DELETE _repl_log:..=5;")
            .await
            .unwrap();
    }
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:8 SET fence = 0, tag = 'kept';
         UPDATE _repl:state SET applied_fence = 0;",
    )
    .await
    .unwrap();
    assert_eq!(log_of(&cluster, B, &database).await, vec![6, 7, 8]);
    let hooks = recording();
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        let owner = Arc::clone(&hooks) as Arc<dyn Owner>;
        async move { cluster.claim_with(&set_id, "w2", Some(owner)).await }
    });
    wait_stage(&cluster, SnapshotStage::Export).await;
    assert_eq!(
        hooks.tags.lock().unwrap().clone(),
        vec![vec!["kept".to_string()]],
        "lost received tags below the common point"
    );
    cluster.hold_snapshot_at(None);
    let next = claim.await.unwrap().unwrap().unwrap();
    assert_eq!(next.common_point(&set_id, B.0).await, Some(7));
    until_in_sync(&cluster, &set_id, &database, 8).await;
    assert!(!log_tag(&cluster, B, &database, 8).await.contains("kept"));
    drop(next);
    drop_set(&cluster, &database).await;
}

/// Hole skipped. The extra tail is a `hole` and then one tagged entry. `lost`
/// receives the tagged entry and never `hole`.
#[tokio::test]
async fn hole_skipped() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = commit_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:4 SET fence = 0, tag = 'hole';
         UPSERT _repl_log:5 CONTENT { fence: 0, tag: 'kept', body: { statements: [] }, at: time::now() };
         UPDATE _repl:state SET applied_lsn = 5, applied_fence = 0;",
    )
    .await
    .unwrap();
    let hooks = recording();
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        let owner = Arc::clone(&hooks) as Arc<dyn Owner>;
        async move { cluster.claim_with(&set_id, "w2", Some(owner)).await }
    });
    wait_stage(&cluster, SnapshotStage::Export).await;
    let reported = hooks.tags.lock().unwrap().clone();
    assert_eq!(reported, vec![vec!["kept".to_string()]]);
    assert!(
        reported.iter().flatten().all(|tag| tag != "hole"),
        "hole was reported: {reported:?}"
    );
    assert!(log_tag(&cluster, B, &database, 4).await.contains("hole"));
    assert!(log_tag(&cluster, B, &database, 5).await.contains("kept"));
    cluster.hold_snapshot_at(None);
    claim.await.unwrap().unwrap().unwrap();
    // The divergent copy is rebuilt after the claim returns (review M6, D10).
    until_in_sync(&cluster, &set_id, &database, 4).await;
    same_copies(&cluster, &set_id, &database, 4).await;
    assert!(!log_tag(&cluster, B, &database, 4).await.contains("hole"));
    drop_set(&cluster, &database).await;
}

async fn until_state(cluster: &Cluster, set_id: &str, node: &str, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while state(cluster, set_id, node).await != want {
        assert!(Instant::now() < deadline, "{node} did not become {want}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct FieldOwner {
    lost: AtomicUsize,
}

impl Owner for FieldOwner {
    fn schema<'a>(&'a self, _set: &'a str) -> BoxFut<'a, anyhow::Result<Vec<String>>> {
        Box::pin(async {
            Ok(vec![
                "DEFINE TABLE IF NOT EXISTS item SCHEMALESS;".into(),
                "DEFINE FIELD OVERWRITE n ON item TYPE int;".into(),
            ])
        })
    }

    fn rebuild<'a>(&'a self, _set: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn lost<'a>(
        &'a self,
        _set: &'a str,
        _tags: &'a [String],
        _items: &'a [String],
    ) -> BoxFut<'a, anyhow::Result<()>> {
        self.lost.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(()) })
    }
}

/// Version mismatch. :28732 rejects the body once. Its version string differs,
/// so it becomes `failed`. No snapshot, nothing further is sent, and the call
/// is still waiting. :28731 does not move back.
#[tokio::test]
async fn version_mismatch() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectEntry));
    cluster.set_version(&set_id, B.0, Some("0.0.0-test"));
    let write = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    until_state(&cluster, &set_id, B.0, "failed").await;
    assert_eq!(
        reason(&cluster, &set_id, B.0).await.as_deref(),
        Some("version"),
        "a version failure records its reason (D7)"
    );
    let floor = applied(&cluster, A, &database).await;
    assert_eq!(cluster.snapshots(), 0);
    let sent = cluster.sends_to(&set_id, B.0);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "a failed copy was sent"
    );
    assert_eq!(applied(&cluster, A, &database).await, floor);
    assert!(!write.is_finished(), "the call returned without ack 2");
    write.abort();
    drop_set(&cluster, &database).await;
}

/// review M2: a previous writer marked :28732 `refused` and stopped before
/// its repair. The next writer repairs it after the claim: it reads the entry
/// :28732 refused from :28731 and runs the ladder. Versions match and the
/// schema is the same, so the copy is rebuilt and that entry is sent once.
/// :28732 ends `in_sync` at the head.
#[tokio::test]
async fn an_inherited_refused_copy_is_repaired() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 3 {
        assert!(Instant::now() < deadline, ":28732 never reached 3");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    // :28732 refused entry 3, as the previous writer left it.
    let fence2 = log_fence_of(&cluster, A, &database, 2).await;
    let live_b = live(&cluster, B.0, &database).await;
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &live_b,
        &format!(
            "DELETE _repl_log:3; UPDATE _repl:state SET applied_lsn = 2, applied_fence = {fence2};"
        ),
    )
    .await
    .unwrap();
    cluster.upsert_copy(&set_id, B.0, "refused").await.unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 3).await;
    copies_agree(&cluster, &set_id, &database, 3).await;
    assert_eq!(reason(&cluster, &set_id, B.0).await, None);
    drop(next);
    drop_set(&cluster, &database).await;
}

/// review M2: a previous writer marked :28732 `failed` because it was
/// divergent, and stopped before it rebuilt it. The next writer snapshots it
/// from :28731 after the claim, and it ends `in_sync` with :28731's rows.
#[tokio::test]
async fn an_inherited_divergent_copy_is_rebuilt() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 5).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 5 {
        assert!(Instant::now() < deadline, ":28732 never reached 5");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    // Its rows no longer match: only a rebuild brings them back.
    let live_b = live(&cluster, B.0, &database).await;
    raw(&cluster, B.0, B.1, NS, &live_b, "DELETE item;")
        .await
        .unwrap();
    cluster
        .mark_failed(&set_id, B.0, "divergent")
        .await
        .unwrap();
    let shots = cluster.snapshots();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 5).await;
    copies_agree(&cluster, &set_id, &database, 5).await;
    assert_eq!(
        cluster.snapshots(),
        shots + 1,
        "rebuilt more than once, or not by snapshot"
    );
    drop(next);
    drop_set(&cluster, &database).await;
}

/// review M2 / D7: a copy `failed` for a version mismatch is not the writer's
/// to repair. The next writer leaves it `failed`, sends it nothing, and does
/// not snapshot it.
#[tokio::test]
async fn an_inherited_version_failure_is_left() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    cluster.mark_failed(&set_id, B.0, "version").await.unwrap();
    // The versions still differ: the upgrade is not done (review L3).
    cluster.set_version(&set_id, B.0, Some("0.0.0-test"));
    let shots = cluster.snapshots();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let sent = cluster.sends_to(&set_id, B.0);
    write_n(&next, &set_id, 4, 5).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(state(&cluster, &set_id, B.0).await, "failed");
    assert_eq!(
        reason(&cluster, &set_id, B.0).await.as_deref(),
        Some("version")
    );
    assert_eq!(
        cluster.snapshots(),
        shots,
        "a version failure was snapshotted"
    );
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "a version failure was sent entries"
    );
    drop(next);
    drop_set(&cluster, &database).await;
}

/// scale-audit M8: a copy `failed` because it refused the same body again
/// after its rebuild (`refused_again`) is on the next claim's repair list,
/// like a `divergent` copy: once its version matches an in-sync copy's, it is
/// rebuilt. :28732 ends `in_sync` with :28731's rows, by one snapshot.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_inherited_refused_again_copy_is_rebuilt_once_versions_match() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 5).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 5 {
        assert!(Instant::now() < deadline, ":28732 never reached 5");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    // Its rows no longer match: only a rebuild brings them back.
    let live_b = live(&cluster, B.0, &database).await;
    raw(&cluster, B.0, B.1, NS, &live_b, "DELETE item;")
        .await
        .unwrap();
    cluster
        .mark_failed(&set_id, B.0, "refused_again")
        .await
        .unwrap();
    let shots = cluster.snapshots();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 5).await;
    copies_agree(&cluster, &set_id, &database, 5).await;
    assert_eq!(
        cluster.snapshots(),
        shots + 1,
        "rebuilt more than once, or not by snapshot"
    );
    assert_eq!(reason(&cluster, &set_id, B.0).await, None);
    drop(next);
    drop_set(&cluster, &database).await;
}

/// scale-audit M8: the `refused_again` repair waits for the versions to match
/// (as the `version` one does, review L3). On another engine version the copy
/// stays `failed{refused_again}`, is sent nothing, and is not snapshotted.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_inherited_refused_again_copy_on_another_version_is_left() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    cluster
        .mark_failed(&set_id, B.0, "refused_again")
        .await
        .unwrap();
    // The node was not upgraded: its version still differs.
    cluster.set_version(&set_id, B.0, Some("0.0.0-test"));
    let shots = cluster.snapshots();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let sent = cluster.sends_to(&set_id, B.0);
    write_n(&next, &set_id, 4, 5).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(state(&cluster, &set_id, B.0).await, "failed");
    assert_eq!(
        reason(&cluster, &set_id, B.0).await.as_deref(),
        Some("refused_again")
    );
    assert_eq!(
        cluster.snapshots(),
        shots,
        "a copy on another version was snapshotted"
    );
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "a copy on another version was sent entries"
    );
    drop(next);
    drop_set(&cluster, &database).await;
}

/// scale-audit M8: a repair that fails on a transient fault is retried, not
/// left until a restart. :28732 refuses entry 4; its repair's snapshot is held
/// at `L0` and :28731 is stopped before the export, so the export fails and
/// the copy stays `refused`. :28731 comes back; the ladder runs again and
/// :28732 ends `in_sync` with :28731, under the same writer.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_failed_repair_is_retried() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 3 {
        assert!(Instant::now() < deadline, ":28732 never reached 3");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectEntry));
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    let write = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    wait_stage(&cluster, SnapshotStage::L0).await;
    // The reference is briefly unreachable: the export fails.
    let stopped = Stopped::search_0();
    cluster.hold_snapshot_at(None);
    let got = tokio::time::timeout(Duration::from_secs(20), write)
        .await
        .expect("the write did not return")
        .expect("the write failed")
        .expect("ack 1 on :28731");
    assert_eq!(got, 4);
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "refused",
        "a repair whose export failed"
    );
    // `Stopped` starts :28731 again and waits for `/health`.
    drop(stopped);
    until_state(&cluster, &set_id, B.0, "in_sync").await;
    same_copies(&cluster, &set_id, &database, 4).await;
    assert_eq!(cluster.snapshots(), 2, "one failed, one retried");
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// A 2 s lease renewed every 200 ms, so a renew outage outlives the lease.
fn short_lease() -> Config {
    let mut config = config();
    config.lease = Duration::from_secs(2);
    config.renew = Duration::from_millis(200);
    config
}

/// review M10: renews fail for longer than the lease (Postgres down). The
/// writer is not stopped: writes are refused while the lease is past its
/// expiry, and once a renew succeeds again, with no other holder in between,
/// it keeps its fence and the next write takes the next lsn.
#[tokio::test]
async fn a_failed_renew_is_retried() {
    let _guard = lock();
    let cluster = cluster_with(short_lease()).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let fence = writer.fence();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.fail_renews(25);
    // 25 failed renews take about 5 s. The 2 s lease lapses within them.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let refused = writer
        .write(&set_id, doc(3), "t")
        .await
        .expect_err("a write landed after the lease expired");
    assert!(
        format!("{refused:#}").contains("lease expired"),
        "unexpected write error: {refused:#}"
    );
    assert!(!writer.is_stopped(), "one failed renew stopped the writer");
    let deadline = Instant::now() + Duration::from_secs(20);
    let lsn = loop {
        match writer.write(&set_id, doc(3), "t").await {
            Ok(lsn) => break lsn,
            Err(err) => {
                assert!(
                    format!("{err:#}").contains("lease expired"),
                    "unexpected write error: {err:#}"
                );
                assert!(Instant::now() < deadline, "the renew never came back");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    assert_eq!(lsn, 3);
    assert_eq!(writer.fence(), fence);
    assert!(!writer.is_stopped());
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review M10: while renews fail, the lease expires, another holder claims it
/// and lets it lapse in turn. The first writer's next renew takes the lease
/// back with a newer fence than its own. Its copies may hold the other
/// holder's entries, so it stops, and it gives the lease back so the next
/// process does not wait out a lease nobody uses.
#[tokio::test]
async fn a_renew_after_another_holder_stops_and_releases() {
    let _guard = lock();
    let cluster = cluster_with(short_lease()).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.fail_renews(u32::MAX);
    let lease = format!("writer:{set_id}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let other = loop {
        if let Some(other) = cluster.claim(&set_id, "w2").await.unwrap() {
            break other;
        }
        assert!(Instant::now() < deadline, "the lease never expired");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(other.fence() > writer.fence());
    other.stop_renew();
    cluster.expire_lease(&lease).await.unwrap();
    cluster.fail_renews(0);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !writer.is_stopped() {
        assert!(
            Instant::now() < deadline,
            "a renew with a newer fence did not stop the writer"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let next = cluster
        .claim(&set_id, "w3")
        .await
        .unwrap()
        .expect("the stopped writer gave the lease back");
    assert!(next.fence() > other.fence());
    drop(next);
    drop(other);
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review M7: :28732 rejects one body once, an engine error the classifier
/// does not know. The resend that would confirm a refusal applies, so the
/// copy is never `refused`: no repair, no snapshot, and both copies hold the
/// entry.
#[tokio::test]
async fn a_one_off_body_error_is_not_a_refusal() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    let shots = cluster.snapshots();
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyOnce));
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    write_n(&writer, &set_id, 5, 6).await;
    same_copies(&cluster, &set_id, &database, 6).await;
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(cluster.snapshots(), shots, "a one-off error was repaired");
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// Schema drift. The owner's field definition uses `OVERWRITE`. :28732's
/// `ASSERT` rejects the next body. `ensure` restores the definition, one
/// resend applies, and the copy is `in_sync`. No snapshot.
#[tokio::test]
async fn schema_drift() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let mut writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let hooks = Arc::new(FieldOwner {
        lost: AtomicUsize::new(0),
    });
    writer.set_owner(Arc::clone(&hooks) as Arc<dyn Owner>);
    write_n(&writer, &set_id, 1, 3).await;
    let sent = cluster.sends_to(&set_id, B.0);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "DEFINE TABLE IF NOT EXISTS item SCHEMALESS;
         DEFINE FIELD OVERWRITE n ON item TYPE int ASSERT $value > 1000;",
    )
    .await
    .unwrap();
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(cluster.snapshots(), 0, "a schema repair was snapshotted");
    // The body, the resend that confirms the refusal (M7), and the one
    // resend after `ensure`.
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent + 3,
        "the repair was not exactly one resend"
    );
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    same_copies(&cluster, &set_id, &database, 4).await;
    drop_set(&cluster, &database).await;
}

/// scale-audit M9: :28732 misses entry 4 and, before it catches up, its `n`
/// field gets an `ASSERT` the replay cannot pass. One refused replay is not a
/// refusal: the copy is `lagging`, for the next job. Refused again at the same
/// lsn, it is `refused` and the ladder runs as for a live refusal: `ensure`
/// changes nothing, the snapshot from :28731 removes the drift, and the resend
/// applies. `in_sync` after two refused replays, not the same replay refused
/// for good.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_catch_up_refusal_is_refused_on_the_second_replay() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    // Down for the writer when entry 4 lands: the send fails as a transport
    // error, the copy is `lagging`, and the entry is not on its lane.
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    until_state(&cluster, &set_id, B.0, "lagging").await;
    cluster.set_fault(&set_id, B.0, None);
    // Schema drift on the copy that is behind, before it catches up.
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "DEFINE TABLE IF NOT EXISTS item SCHEMALESS;
         DEFINE FIELD OVERWRITE n ON item TYPE int ASSERT $value > 1000;",
    )
    .await
    .unwrap();
    let shots = cluster.snapshots();
    // The first refused replay: `lagging`, for the next job. Not `refused`.
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("the replay of 4 is refused");
    assert!(
        format!("{err:#}").contains("catch-up refused at lsn 4"),
        "{err:#}"
    );
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    assert_eq!(writer.rejected_replays(), 1);
    assert_eq!(applied(&cluster, B, &database).await, 3);
    // The second refusal of the same lsn: `refused`, and the ladder's rebuild
    // waits here, so the state is seen before the resend repairs the copy.
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("the replay of 4 is refused again");
    assert!(
        format!("{err:#}").contains("catch-up refused at lsn 4"),
        "{err:#}"
    );
    assert_eq!(writer.rejected_replays(), 2);
    until_state(&cluster, &set_id, B.0, "refused").await;
    wait_stage(&cluster, SnapshotStage::L0).await;
    assert_eq!(state(&cluster, &set_id, B.0).await, "refused");
    assert_eq!(
        applied(&cluster, B, &database).await,
        3,
        "the refused entry was replayed again"
    );
    cluster.hold_snapshot_at(None);
    until_in_sync(&cluster, &set_id, &database, 4).await;
    same_copies(&cluster, &set_id, &database, 4).await;
    assert_eq!(
        writer.rejected_replays(),
        2,
        "the same replay was refused again"
    );
    assert_eq!(
        cluster.snapshots(),
        shots + 1,
        "the repair did not run exactly one snapshot"
    );
    drop_set(&cluster, &database).await;
}

/// scale-audit M9, the trade-off: one refused replay is not a refusal. The
/// drift is gone before the next job, whose replay applies: the copy is
/// `in_sync`, was never `refused`, and no repair ran.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_one_off_catch_up_refusal_is_not_a_refusal() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    until_state(&cluster, &set_id, B.0, "lagging").await;
    cluster.set_fault(&set_id, B.0, None);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "DEFINE TABLE IF NOT EXISTS item SCHEMALESS;
         DEFINE FIELD OVERWRITE n ON item TYPE int ASSERT $value > 1000;",
    )
    .await
    .unwrap();
    let shots = cluster.snapshots();
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("the replay of 4 is refused");
    assert!(
        format!("{err:#}").contains("catch-up refused at lsn 4"),
        "{err:#}"
    );
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    assert_eq!(writer.rejected_replays(), 1);
    // The drift is gone before the next job.
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "DEFINE FIELD OVERWRITE n ON item TYPE int;",
    )
    .await
    .unwrap();
    writer
        .catch_up(&set_id)
        .await
        .expect("the replay of 4 applies now");
    assert_eq!(writer.rejected_replays(), 1);
    until_in_sync(&cluster, &set_id, &database, 4).await;
    same_copies(&cluster, &set_id, &database, 4).await;
    assert_eq!(cluster.snapshots(), shots, "a one-off refusal was repaired");
    drop_set(&cluster, &database).await;
}

/// Schema already matches. The body fails once and `ensure` changes nothing,
/// so there is no resend. The snapshot's `empty` and `state` stops match the
/// committed copy. The call returns that lsn. `lost` is not called.
#[tokio::test]
async fn schema_already_matches() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let mut writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let hooks = recording();
    writer.set_owner(Arc::clone(&hooks) as Arc<dyn Owner>);
    let writer = std::sync::Arc::new(writer);
    write_n(&writer, &set_id, 1, 3).await;
    let sent = cluster.sends_to(&set_id, B.0);
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectEntry));
    cluster.hold_snapshot_at(Some(SnapshotStage::Empty));
    let write = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    wait_stage(&cluster, SnapshotStage::Empty).await;
    // The body and the resend that confirms the refusal (M7). `ensure`
    // changed nothing, so the repair has not resent it.
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent + 2,
        "ensure changed nothing, so the body was resent"
    );
    not_imported(&cluster, &database).await;
    let kept = rows(&cluster, A, &database).await;
    let l0 = state_number(&cluster, A, &database, "applied_lsn").await;
    let l0_fence = state_number(&cluster, A, &database, "applied_fence").await;
    cluster.hold_snapshot_at(Some(SnapshotStage::State));
    wait_stage(&cluster, SnapshotStage::State).await;
    assert_eq!(rows(&cluster, A, &database).await, kept);
    assert_eq!(
        state_number(&cluster, B, &database, "applied_lsn").await,
        l0
    );
    assert_eq!(
        state_number(&cluster, B, &database, "applied_fence").await,
        l0_fence
    );
    cluster.hold_snapshot_at(None);
    assert_eq!(write.await.unwrap().unwrap(), 4);
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    assert_eq!(applied(&cluster, A, &database).await, l0);
    drop_set(&cluster, &database).await;
}

/// Rejected body. :28732 fails the body once, then the snapshot rebuilds it.
/// The waiting call returns that lsn. :28731 does not move back. `lost` is
/// not called.
#[tokio::test]
async fn rejected_body() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let mut writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let hooks = recording();
    writer.set_owner(Arc::clone(&hooks) as Arc<dyn Owner>);
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectEntry));
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    assert_eq!(applied(&cluster, A, &database).await, 4);
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(cluster.snapshots(), 1);
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    same_copies(&cluster, &set_id, &database, 4).await;
    drop_set(&cluster, &database).await;
}

/// Rejected after rebuild. :28732 fails every body. One snapshot runs, the
/// same entry is refused again, and the copy is `failed`. Nothing is sent
/// after that. The call is still waiting.
#[tokio::test]
async fn rejected_after_rebuild() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let mut writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let hooks = recording();
    writer.set_owner(Arc::clone(&hooks) as Arc<dyn Owner>);
    let writer = std::sync::Arc::new(writer);
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyAlways));
    let write = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    until_state(&cluster, &set_id, B.0, "failed").await;
    assert_eq!(cluster.snapshots(), 1);
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    let floor = applied(&cluster, A, &database).await;
    let sent = cluster.sends_to(&set_id, B.0);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(cluster.sends_to(&set_id, B.0), sent);
    assert_eq!(cluster.snapshots(), 1, "a second snapshot ran");
    assert_eq!(applied(&cluster, A, &database).await, floor);
    assert!(!write.is_finished(), "the call returned without ack 2");
    write.abort();
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// recover.md step 3: occupied lsn and refused copies.
// ---------------------------------------------------------------------------

async fn log_of(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> Vec<i64> {
    let database = live(cluster, node, database).await;
    log_ids(cluster, node, url, NS, &database, 1, 1000)
        .await
        .unwrap_or_default()
}

/// The call has not returned after `wait`.
async fn still_waiting<T>(task: &tokio::task::JoinHandle<T>, wait: Duration) {
    tokio::time::sleep(wait).await;
    assert!(
        !task.is_finished(),
        "the call returned while the lsn was unsettled"
    );
}

/// Occupied lsn, reply lost: :28732 applies entry 4 but the writer never hears
/// back. With `ack` 2 the lsn stays occupied; the same entry is resent at once
/// (a 2 s probe is not waited), :28732 answers `already`, and the call returns
/// `Ok(4)`. One log row per lsn.
#[tokio::test]
async fn occupied_lsn_resend_already() {
    let _guard = lock();
    let mut config = config();
    config.probe = Duration::from_secs(2);
    let cluster = cluster_with(config).await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    let before = cluster.sends_to(&set_id, B.0);
    cluster.set_fault(&set_id, B.0, Some(Fault::DropReplyOnce));
    let started = Instant::now();
    let lsn = writer
        .write(&set_id, doc(4), "t")
        .await
        .expect("Ok once both hold it");
    let elapsed = started.elapsed();
    assert_eq!(lsn, 4, "the same lsn, not a new one");
    assert!(
        elapsed < Duration::from_secs(1),
        "waited a probe interval before resend: {elapsed:?}"
    );
    assert!(
        cluster.sends_to(&set_id, B.0) >= before + 2,
        "entry 4 was resent to :28732"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(writer.write(&set_id, doc(5), "t").await.unwrap(), 5);
    drop_set(&cluster, &database).await;
}

/// Occupied lsn, connection down: :28732 cannot be reached, so entry 4 sits on
/// :28731 alone. The call waits, a second write gets no new lsn, and :28731's
/// log stays at 4. When :28732 answers again, the resend applies (`ok`), the
/// first call returns `Ok(4)` and the second `Ok(5)`, in order on both copies.
#[tokio::test]
async fn occupied_lsn_holds_the_set() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    let first = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    still_waiting(&first, Duration::from_secs(1)).await;
    let second = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(5), "t").await })
    };
    still_waiting(&second, Duration::from_secs(1)).await;
    assert_eq!(
        log_of(&cluster, A, &database).await,
        vec![1, 2, 3, 4],
        "no new lsn while 4 is occupied"
    );
    cluster.set_fault(&set_id, B.0, None);
    assert_eq!(first.await.unwrap().unwrap(), 4);
    assert_eq!(second.await.unwrap().unwrap(), 5);
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4, 5]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4, 5]);
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    drop_set(&cluster, &database).await;
}

/// Occupied lsn: several waiters sit at the gate. None fails with "unsettled
/// lsn"; they issue in order once the occupied write settles.
#[tokio::test]
async fn occupied_gate_waiters_do_not_fail() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    let first = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    still_waiting(&first, Duration::from_secs(1)).await;
    let mut waiters = Vec::new();
    for n in 5..=9 {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        waiters.push(tokio::spawn(async move {
            writer.write(&set_id, doc(n), "t").await
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for task in &waiters {
        assert!(
            !task.is_finished(),
            "a waiter returned while the lsn was occupied"
        );
    }
    cluster.set_fault(&set_id, B.0, None);
    assert_eq!(first.await.unwrap().unwrap(), 4);
    let mut got = Vec::new();
    for task in waiters {
        let lsn = task
            .await
            .unwrap()
            .unwrap_or_else(|err| panic!("waiter failed: {err:#}"));
        got.push(lsn);
    }
    got.sort();
    assert_eq!(got, vec![5, 6, 7, 8, 9]);
    assert_eq!(
        log_of(&cluster, A, &database).await,
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9]
    );
    drop_set(&cluster, &database).await;
}

/// Occupied lsn: five waiters sleep on `Notify`. A 20 ms poll would wake each
/// waiter ~50 times a second (~250 waits in 1 s). They wait once each.
#[tokio::test]
async fn occupied_gate_waiters_sleep_on_notify() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    let first = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    still_waiting(&first, Duration::from_secs(1)).await;
    let before = writer.occupied_gate_waits();
    let mut waiters = Vec::new();
    for n in 5..=9 {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        waiters.push(tokio::spawn(async move {
            writer.write(&set_id, doc(n), "t").await
        }));
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let waits = writer.occupied_gate_waits() - before;
    assert!(
        waits >= 5,
        "waiters never waited on the occupied gate: {waits}"
    );
    assert!(
        waits < 40,
        "occupied gate still polled every 20 ms ({waits} waits in 1 s; ~250 would be five waiters polling)"
    );
    for task in &waiters {
        assert!(
            !task.is_finished(),
            "a waiter returned while the lsn was occupied"
        );
    }
    cluster.set_fault(&set_id, B.0, None);
    assert_eq!(first.await.unwrap().unwrap(), 4);
    let mut got = Vec::new();
    for task in waiters {
        let lsn = task
            .await
            .unwrap()
            .unwrap_or_else(|err| panic!("waiter failed: {err:#}"));
        got.push(lsn);
    }
    got.sort();
    assert_eq!(got, vec![5, 6, 7, 8, 9]);
    drop_set(&cluster, &database).await;
}

/// Wipe :28732, `ack` 2: write 4's `gap` starts catch-up. `settle_short` must
/// not resend 4 behind that job (L5). One live gap send plus four catch-up
/// applies, no extra `Job::Entry` from the resend loop.
#[tokio::test]
async fn settle_short_does_not_resend_behind_catch_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    let before_short = writer.short_resends(&set_id, B.0).await;
    let before_sends = cluster.sends_to(&set_id, B.0);
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    let short = writer.short_resends(&set_id, B.0).await - before_short;
    let sent = cluster.sends_to(&set_id, B.0) - before_sends;
    assert_eq!(
        short, 0,
        "settle_short resent entry 4 behind catch-up ({short} short resends)"
    );
    assert_eq!(
        sent, 5,
        "expected 1 gap send + 4 catch-up applies, not a resend behind catch-up (sent {sent})"
    );
    same_copies(&cluster, &set_id, &database, 4).await;
    drop_set(&cluster, &database).await;
}

/// A closed lane during issue rolls the head back and clears `unsettled`, so
/// the next write can reuse the lsn.
#[tokio::test]
async fn lane_closed_rolls_back_and_clears_unsettled() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    writer.close_lanes(&set_id).await;
    let err = writer
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("lane closed");
    assert!(format!("{err:#}").contains("lane closed"), "{err:#}");
    assert_eq!(
        writer.writer_head(&set_id).await,
        3,
        "head did not roll back"
    );
    assert!(
        writer.unsettled_lsns(&set_id).await.is_empty(),
        "lsn stayed unsettled: {:?}",
        writer.unsettled_lsns(&set_id).await
    );
    writer.reopen_lanes(&set_id).await;
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    drop_set(&cluster, &database).await;
}

/// A resource error (disk full) is not a refusal: :28732 is resent the same
/// entry, takes it, and stays a normal copy.
#[tokio::test]
async fn resource_error_is_resent() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::ResourceOnce));
    assert_eq!(writer.write(&set_id, doc(3), "t").await.unwrap(), 3);
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3]);
    drop_set(&cluster, &database).await;
}

/// Refused copy: `ack` 2, :28732 rejects every body. Repair snapshots once,
/// the same entry is refused again, and the copy is `failed`. Nothing is sent
/// after that. :28731 keeps entry 4. The call has not returned.
#[tokio::test]
async fn refused_copy() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyAlways));
    let first = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(4), "t").await })
    };
    until_state(&cluster, &set_id, B.0, "failed").await;
    assert_eq!(cluster.snapshots(), 1, "a second snapshot ran");
    assert_eq!(
        applied(&cluster, A, &database).await,
        4,
        ":28731 kept entry 4"
    );
    let sent = cluster.sends_to(&set_id, B.0);
    let watch_until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < watch_until {
        assert_eq!(applied(&cluster, A, &database).await, 4, ":28731 went back");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "a failed copy was sent another entry"
    );
    assert!(!first.is_finished(), "the call returned without ack 2");
    let second = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(5), "t").await })
    };
    still_waiting(&second, Duration::from_millis(500)).await;
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(state(&cluster, &set_id, B.0).await, "failed");
    assert_eq!(cluster.health(&set_id).await.unwrap(), Health::Red);
    first.abort();
    second.abort();
    drop_set(&cluster, &database).await;
}

/// Every copy rejects the body: it is bad. Nobody committed it, so the head
/// rolls back, the caller gets the error, and no copy is `refused`. The next
/// write takes the same lsn.
#[tokio::test]
async fn all_copies_refuse() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, A.0, Some(Fault::RejectBodyOnce));
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyOnce));
    let err = writer
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("a body every copy rejects fails");
    assert!(format!("{err:#}").contains("rejected the body"), "{err:#}");
    for node in [A.0, B.0] {
        assert_eq!(state(&cluster, &set_id, node).await, "in_sync", "{node}");
    }
    assert_eq!(
        writer.write(&set_id, doc(4), "t").await.unwrap(),
        4,
        "head rolled back"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    drop_set(&cluster, &database).await;
}

/// A schema assertion whose message contains `closed` is a body rejection,
/// not a transport error. Both copies stay `in_sync`; they are not `lagging`.
#[tokio::test]
async fn closed_at_assertion_is_refused_not_lagging() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    for (node, url) in [A, B] {
        raw(
            &cluster,
            node,
            url,
            NS,
            &database,
            "DEFINE TABLE OVERWRITE closed_evt SCHEMAFULL; DEFINE FIELD closed_at ON closed_evt TYPE datetime;",
        )
        .await
        .unwrap();
    }
    let err = writer
        .write(
            &set_id,
            Body::new().upsert("closed_evt:1", serde_json::json!({ "n": 4 })),
            "t",
        )
        .await
        .expect_err("missing closed_at is a body rejection");
    let text = format!("{err:#}");
    assert!(
        text.contains("closed_at") || text.contains("NONE") || text.contains("datetime"),
        "{text}"
    );
    for node in [A.0, B.0] {
        assert_eq!(
            state(&cluster, &set_id, node).await,
            "in_sync",
            "{node} became lagging on a schema assertion"
        );
    }
    drop_set(&cluster, &database).await;
}

/// Nobody committed, every miss transport, and no send left a socket (the
/// copies are not reached): the entry never became history. The head rolls
/// back and the caller gets the error; the lsn is not occupied.
#[tokio::test]
async fn nobody_committed_rolls_back() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.set_fault(&set_id, A.0, Some(Fault::DropConnection));
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    let err = timeout_write(&writer, &set_id, 3)
        .await
        .expect_err("no copy took it");
    assert!(!format!("{err:#}").is_empty());
    cluster.set_fault(&set_id, A.0, None);
    cluster.set_fault(&set_id, B.0, None);
    writer.catch_up(&set_id).await.expect("copies answer again");
    assert_eq!(
        writer.write(&set_id, doc(3), "t").await.unwrap(),
        3,
        "head rolled back"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3]);
    drop_set(&cluster, &database).await;
}

/// DropConnection on both copies while two writes overlap: neither entry
/// lands (no send left a socket), the head is past every copy, and without a
/// rederive every later write would get `gap` and fail. After the fault is
/// cleared the set takes the next write at the copies' real head, and both
/// logs stay contiguous.
#[tokio::test]
async fn overlapping_drop_connection_does_not_kill_the_set() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, A.0, Some(Fault::DropConnectionSlowOnce));
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnectionSlowOnce));
    let older = spawn_write(&writer, &set_id, 4);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let newer = spawn_write(&writer, &set_id, 5);
    tokio::time::timeout(Duration::from_secs(15), older)
        .await
        .expect("older write must not hang")
        .unwrap()
        .expect_err("older write did not reach a copy");
    tokio::time::timeout(Duration::from_secs(15), newer)
        .await
        .expect("newer write must not hang")
        .unwrap()
        .expect_err("newer write did not land");
    cluster.set_fault(&set_id, A.0, None);
    cluster.set_fault(&set_id, B.0, None);
    assert_eq!(
        timeout_write(&writer, &set_id, 4).await.unwrap(),
        4,
        "head rederived from the copies, not left at 5"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    drop_set(&cluster, &database).await;
}

/// review M4: the same overlapping drop, while no copy answers a state read
/// either, so the rederive reaches nothing and leaves the head past every
/// copy. It runs again when the set is next used: once the copies answer,
/// the first write takes the copies' real head, not an lsn behind a gap.
#[tokio::test]
async fn a_rederive_that_reached_no_copy_runs_again() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.hold_state(A.0, A.1, true).await.unwrap();
    cluster.hold_state(B.0, B.1, true).await.unwrap();
    cluster.set_fault(&set_id, A.0, Some(Fault::DropConnectionSlowOnce));
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnectionSlowOnce));
    let older = spawn_write(&writer, &set_id, 4);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let newer = spawn_write(&writer, &set_id, 5);
    tokio::time::timeout(Duration::from_secs(15), older)
        .await
        .expect("older write must not hang")
        .unwrap()
        .expect_err("older write did not reach a copy");
    tokio::time::timeout(Duration::from_secs(15), newer)
        .await
        .expect("newer write must not hang")
        .unwrap()
        .expect_err("newer write did not land");
    cluster.set_fault(&set_id, A.0, None);
    cluster.set_fault(&set_id, B.0, None);
    cluster.hold_state(A.0, A.1, false).await.unwrap();
    cluster.hold_state(B.0, B.1, false).await.unwrap();
    assert_eq!(
        timeout_write(&writer, &set_id, 4).await.unwrap(),
        4,
        "the head stayed past every copy"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    drop_set(&cluster, &database).await;
}

/// C1 (D2): :28732 holds another body at lsn 4 under this fence, as a
/// rolled-back entry that still landed there would. The write of 4 is not
/// `already` there: the guard compares the digest of the logged body, answers
/// `divergent`, and the copy is rebuilt from :28731. The call returns `Ok(4)`
/// with both copies holding the same rows. The log row carries the digest of
/// its body, and a body read back from the row digests the same.
#[tokio::test]
async fn a_second_body_at_the_same_lsn_is_divergent() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    let fence = writer.fence();
    let planted = apply(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &Entry {
            lsn: 4,
            prev: 3,
            prev_fence: fence,
            fence,
            tag: "planted".into(),
            at: "2026-12-06T00:00:00Z".into(),
            body: doc(99),
        },
    )
    .await
    .unwrap();
    assert!(matches!(planted.status, ApplyStatus::Ok), "{planted:?}");
    let digest = raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "SELECT VALUE digest FROM ONLY _repl_log:4;",
    )
    .await
    .unwrap();
    let digest = digest
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'')
        .to_string();
    assert_eq!(
        digest,
        doc(99).digest(),
        "the log row does not carry the digest of its body"
    );
    let body = sql_json(
        B,
        &format!("USE NS {NS} DB `{database}`; SELECT VALUE body FROM ONLY _repl_log:4;"),
    );
    let read_back = Body::from_logged(&body).expect("a logged body");
    assert_eq!(
        read_back.digest(),
        digest,
        "a body read back from the row digests differently"
    );
    let snapshots = cluster.snapshots();
    assert_eq!(
        timeout_write(&writer, &set_id, 4)
            .await
            .expect("the call returns once the copy is rebuilt"),
        4
    );
    assert!(
        cluster.snapshots() > snapshots,
        ":28732 kept another body at lsn 4"
    );
    until_in_sync(&cluster, &set_id, &database, 4).await;
    same_copies(&cluster, &set_id, &database, 4).await;
    drop_set(&cluster, &database).await;
}

/// C1 step 4: a catch-up finds :28732 above the head (it holds lsn 4, which
/// the writer never issued). The copy is not made `in_sync` at an lsn the
/// head does not know: the head is rederived from the copies and :28731 is
/// caught up from :28732's log. The next write takes lsn 5, not 4.
#[tokio::test]
async fn a_copy_found_above_the_head_moves_the_head() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    let fence = writer.fence();
    apply(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &Entry {
            lsn: 4,
            prev: 3,
            prev_fence: fence,
            fence,
            tag: "late".into(),
            at: "2026-12-06T00:00:00Z".into(),
            body: doc(4),
        },
    )
    .await
    .unwrap();
    writer.force_lagging(&set_id, B.0).await.unwrap();
    writer.catch_up(&set_id).await.expect("catch-up");
    assert_eq!(
        writer.writer_head(&set_id).await,
        4,
        "the head stayed below the copy"
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while applied(&cluster, A, &database).await < 4
        || state(&cluster, &set_id, A.0).await != "in_sync"
    {
        assert!(
            Instant::now() < deadline,
            ":28731 was not caught up from the copy above the head"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        timeout_write(&writer, &set_id, 5).await.unwrap(),
        5,
        "the next write took the lsn the copy already held"
    );
    same_copies(&cluster, &set_id, &database, 5).await;
    drop_set(&cluster, &database).await;
}

/// review L8: Postgres was restored from an older backup, so the lease hands
/// out a fence below the one the copies already store. The claim raises its
/// fence past the stored one and proceeds, instead of failing `fenced` until
/// enough restarts catch up. The next write lands under the raised fence.
#[tokio::test]
async fn a_claim_after_a_postgres_restore_raises_its_fence() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    // The copies remember a fence the restored lease row has never handed out.
    for node in [A, B] {
        let live = live(&cluster, node.0, &database).await;
        raw(
            &cluster,
            node.0,
            node.1,
            NS,
            &live,
            "UPDATE _repl:state SET fence = 40;",
        )
        .await
        .unwrap();
    }
    let next = cluster
        .claim(&set_id, "w2")
        .await
        .expect("a claim after a restore")
        .expect("lease");
    assert!(
        next.fence() > 40,
        "fence {} did not pass the stored 40",
        next.fence()
    );
    assert_eq!(timeout_write(&next, &set_id, 4).await.unwrap(), 4);
    assert_eq!(
        state_number(&cluster, A, &database, "fence").await,
        next.fence()
    );
    drop(next);
    drop_set(&cluster, &database).await;
}

/// `REPL_DOWN_MS` of 1 s, so a silent node is down quickly.
fn quick_down() -> Config {
    let mut config = config();
    config.down = Duration::from_secs(1);
    config
}

/// review M3: no copy answers the claim (both state reads held, as a
/// partition that drops packets). The claim does not wait forever: after
/// `down` it returns with every copy unseen, and a write waits on the set.
/// Once the copies answer, the next write takes the copies' real head.
#[tokio::test]
async fn a_claim_no_copy_answers_opens_after_down() {
    let _guard = lock();
    let cluster = cluster_with(quick_down()).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 3 {
        assert!(Instant::now() < deadline, ":28732 never reached 3");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    cluster.hold_state(A.0, A.1, true).await.unwrap();
    cluster.hold_state(B.0, B.1, true).await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(15), cluster.claim(&set_id, "w2"))
        .await
        .expect("a claim nobody answers must still return")
        .unwrap()
        .expect("lease");
    let waiting = next
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("a write went out while no copy answered");
    assert!(format!("{waiting:#}").contains("unseen"), "{waiting:#}");
    cluster.hold_state(A.0, A.1, false).await.unwrap();
    cluster.hold_state(B.0, B.1, false).await.unwrap();
    assert_eq!(timeout_write(&next, &set_id, 4).await.unwrap(), 4);
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    drop(next);
    drop_set(&cluster, &database).await;
}

/// review M3: on an `ack` 1 set, :28732 is silent at the claim. It may hold
/// the only acked tip, so the next lsn waits for it, but only for `down`:
/// then it is `lagging`, the write goes to :28731, and when :28732 answers
/// again it is caught up.
#[tokio::test]
async fn an_unseen_copy_stops_blocking_after_down() {
    let _guard = lock();
    let cluster = cluster_with(quick_down()).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 3 {
        assert!(Instant::now() < deadline, ":28732 never reached 3");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    cluster.hold_state(B.0, B.1, true).await.unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let early = next
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("the next lsn did not wait for the silent copy");
    assert!(format!("{early:#}").contains("unseen"), "{early:#}");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(timeout_write(&next, &set_id, 4).await.unwrap(), 4);
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    cluster.hold_state(B.0, B.1, false).await.unwrap();
    next.catch_up(&set_id).await.expect("catch up :28732");
    until_in_sync(&cluster, &set_id, &database, 4).await;
    drop(next);
    drop_set(&cluster, &database).await;
}

/// scale-audit L9: "silent for `down`" counts from the copy's last sighting,
/// not from the claim. :28732 is unseen at the claim, answers once (behind
/// the head, so the admit fails after the sighting and the copy stays
/// unseen), and is silent again: the claim is already older than `down`, but
/// the copy is left out only `down` after that answer.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_unseen_copy_is_silent_for_down_since_it_was_last_seen() {
    let _guard = lock();
    let cluster = cluster_with(quick_down()).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 3 {
        assert!(Instant::now() < deadline, ":28732 never reached 3");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    // Behind the head with nothing on disk: its admit needs a catch-up.
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    cluster.hold_state(B.0, B.1, true).await.unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let early = next
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("the next lsn did not wait for the silent copy");
    assert!(format!("{early:#}").contains("unseen"), "{early:#}");
    // The claim is older than `down`. :28732 answers: it was seen. A copy
    // still in `unseen` cannot start a catch-up (`Mover::start` refuses it),
    // so the admit fails after the sighting and the copy stays unseen. Had
    // it stayed silent it would be left out now, and the write would go
    // through.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    cluster.hold_state(B.0, B.1, false).await.unwrap();
    let seen = next
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("L9: an unseen copy behind the head is not admitted at once");
    assert!(format!("{seen:#}").contains("unseen"), "{seen:#}");
    // Silent again at once. Less than `down` since it answered, it still
    // blocks, however old the claim is.
    cluster.hold_state(B.0, B.1, true).await.unwrap();
    let again = next
        .write(&set_id, doc(4), "t")
        .await
        .expect_err("L9: a copy silent for less than `down` since it was seen still blocks");
    assert!(format!("{again:#}").contains("unseen"), "{again:#}");
    assert_ne!(
        state(&cluster, &set_id, B.0).await,
        "lagging",
        "L9: left out before `down` since its last sighting"
    );
    // `down` after that answer it is left out, as an unseen copy always was.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(timeout_write(&next, &set_id, 4).await.unwrap(), 4);
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    cluster.hold_state(B.0, B.1, false).await.unwrap();
    next.catch_up(&set_id).await.expect("catch up :28732");
    until_in_sync(&cluster, &set_id, &database, 4).await;
    drop(next);
    drop_set(&cluster, &database).await;
}

/// scale-audit L9: lsn 8 makes :28732 `lagging` (8 entries behind, its sends
/// held), and its state row is written in Postgres after the entry was
/// issued. That write fails: the entry may still commit, so the write returns
/// its lsn. An error there re-ran the job at a new lsn while a copy could
/// still hold the first body.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_failed_lagging_state_write_does_not_fail_the_write() {
    let _guard = lock();
    let mut config = config();
    config.lag_entries = 8;
    let cluster = cluster_with(config).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    cluster.set_fault(&set_id, B.0, Some(Fault::HoldSend));
    write_n(&writer, &set_id, 1, 7).await;
    cluster.fail_copy_states(1);
    let lsn = timeout_write(&writer, &set_id, 8)
        .await
        .expect("L9: a failed state write must not fail the write");
    assert_eq!(lsn, 8, "L9: the write returns its lsn");
    // The hook was spent on that copy's row: the row is as it was.
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "in_sync",
        "L9: the lagging row was written, so the hook missed it"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, A, &database).await < 8 {
        assert!(Instant::now() < deadline, ":28731 never reached 8");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cluster.set_fault(&set_id, B.0, None);
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// step 11 review, issue 4: the position sweep stores :28732 at 3. Its volume
/// is then wiped, and it is silent when the next writer claims, so the claim
/// takes its position from `repl_copy.applied_lsn` (3), not from the copy
/// (0). Once it answers again it must be rebuilt from 1, not replayed from 4,
/// and its rows must match :28731's.
#[tokio::test]
async fn a_swept_position_does_not_stand_in_for_a_wiped_copy() {
    let _guard = lock();
    let cluster = cluster_with(quick_down()).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 3 {
        assert!(Instant::now() < deadline, ":28732 never reached 3");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.sweep_positions().await.expect("sweep");
    let stored = |cluster: Cluster, set_id: String| async move {
        cluster
            .copies(&set_id)
            .await
            .unwrap()
            .into_iter()
            .find(|copy| copy.node_id == B.0)
            .map(|copy| copy.applied_lsn)
            .unwrap()
    };
    assert_eq!(
        stored(cluster.clone(), set_id.clone()).await,
        3,
        "the sweep did not store :28732"
    );
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    cluster.hold_state(B.0, B.1, true).await.unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(timeout_write(&next, &set_id, 4).await.unwrap(), 4);
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    cluster.hold_state(B.0, B.1, false).await.unwrap();
    next.catch_up(&set_id).await.expect("catch up :28732");
    until_in_sync(&cluster, &set_id, &database, 4).await;
    assert_eq!(applied(&cluster, B, &database).await, 4);
    assert_eq!(
        rows(&cluster, B, &database).await,
        rows(&cluster, A, &database).await,
        "the wiped copy was replayed from its stored position, not rebuilt"
    );
    next.sweep_positions().await.expect("sweep");
    assert_eq!(
        stored(cluster.clone(), set_id.clone()).await,
        4,
        "the sweep did not store :28732 again"
    );
    drop(next);
    drop_set(&cluster, &database).await;
}

/// review M5 / D9: :28732 is snapshotted while the set keeps writing, and
/// retention runs with `REPL_LOG_RETAIN` of 5. The running job pins the log
/// from where it reads, so retention keeps the entries after `L0` its
/// catch-up needs, and the job finishes. Once it has, the pin is gone and
/// retention trims as usual.
#[tokio::test]
async fn retention_waits_for_a_running_rebuild() {
    let _guard = lock();
    let mut short = config();
    short.log_retain_entries = 5;
    let cluster = cluster_with(short).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    trimmed_and_wiped(&cluster, &writer, &set_id, &database).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging");
    let task = tokio::spawn({
        let writer = std::sync::Arc::clone(&writer);
        let set_id = set_id.clone();
        async move { writer.catch_up(&set_id).await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    write_n(&writer, &set_id, 11, 30).await;
    writer.retain(&set_id).await.unwrap();
    let kept = log_of(&cluster, A, &database).await;
    assert!(
        kept.contains(&11),
        "retention deleted entries the running snapshot still reads: {kept:?}"
    );
    cluster.hold_snapshot_at(None);
    task.await.unwrap().expect("the rebuild's catch-up");
    until_in_sync(&cluster, &set_id, &database, 30).await;
    writer.retain(&set_id).await.unwrap();
    let trimmed = log_of(&cluster, A, &database).await;
    assert!(
        !trimmed.contains(&11),
        "the pin outlived its job: {trimmed:?}"
    );
    drop_set(&cluster, &database).await;
}

/// review M6 / D10: :28732 is behind the oldest log entry when the next
/// writer claims, so it needs a snapshot. The claim does not wait for it:
/// :28731 meets `ack` 1 at the head, the claim returns, and a write lands
/// while that snapshot is held. :28732 is rebuilt in the background and
/// comes back.
#[tokio::test]
async fn a_claim_does_not_wait_for_a_rebuild() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    trimmed_and_wiped(&cluster, &first, &set_id, &database).await;
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    let next = tokio::time::timeout(Duration::from_secs(15), cluster.claim(&set_id, "w2"))
        .await
        .expect("the claim waited for a rebuild")
        .unwrap()
        .expect("lease");
    wait_stage(&cluster, SnapshotStage::L0).await;
    assert_eq!(timeout_write(&next, &set_id, 11).await.unwrap(), 11);
    assert_ne!(state(&cluster, &set_id, B.0).await, "in_sync");
    cluster.hold_snapshot_at(None);
    until_in_sync(&cluster, &set_id, &database, 11).await;
    drop(next);
    drop_set(&cluster, &database).await;
}

/// review M8 / D11: the build cap holds across processes. Two clusters, as two
/// processes, each with `REPL_MAX_BUILDS_PER_NODE` of 1, snapshot a copy on
/// :28732. The second waits for the first's slot in Postgres, and starts
/// once the first has finished.
#[tokio::test]
async fn the_build_cap_holds_across_processes() {
    let _guard = lock();
    let mut one = config();
    one.max_builds_per_node = 1;
    let first_process = cluster_with(one.clone()).await;
    let second_process = cluster_with(one).await;
    let (first_set, first_db) = plain_set(&first_process, 1).await;
    let (second_set, second_db) = plain_set(&second_process, 1).await;
    let first = std::sync::Arc::new(first_process.claim(&first_set, "w").await.unwrap().unwrap());
    let second = std::sync::Arc::new(
        second_process
            .claim(&second_set, "w")
            .await
            .unwrap()
            .unwrap(),
    );
    trimmed_and_wiped(&first_process, &first, &first_set, &first_db).await;
    trimmed_and_wiped(&second_process, &second, &second_set, &second_db).await;
    first_process.hold_snapshot_at(Some(SnapshotStage::L0));
    first.force_lagging(&first_set, B.0).await.unwrap();
    let first_job = tokio::spawn({
        let (writer, set_id) = (std::sync::Arc::clone(&first), first_set.clone());
        async move { writer.catch_up(&set_id).await }
    });
    wait_stage(&first_process, SnapshotStage::L0).await;
    second.force_lagging(&second_set, B.0).await.unwrap();
    let second_job = tokio::spawn({
        let (writer, set_id) = (std::sync::Arc::clone(&second), second_set.clone());
        async move { writer.catch_up(&set_id).await }
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        second_process.snapshots(),
        0,
        "a second process built into :28732 while the first held its only slot"
    );
    first_process.hold_snapshot_at(None);
    first_job.await.unwrap().expect("first rebuild");
    tokio::time::timeout(Duration::from_secs(30), second_job)
        .await
        .expect("the second rebuild never got the slot")
        .unwrap()
        .expect("second rebuild");
    assert_eq!(second_process.snapshots(), 1);
    until_in_sync(&first_process, &first_set, &first_db, 10).await;
    until_in_sync(&second_process, &second_set, &second_db, 10).await;
    drop(first);
    drop(second);
    drop_set(&first_process, &first_db).await;
    drop_set(&second_process, &second_db).await;
}

/// review L6: :28732 is behind, so only a retain limit can trim. Entries 1..=4
/// are two hours old on the copies' clock, and `REPL_LOG_RETAIN_SECS` is one
/// hour. Retention takes the cutoff on the copy and deletes exactly those;
/// the fresh entries stay for :28732.
#[tokio::test]
async fn age_retention_uses_the_copys_clock() {
    let _guard = lock();
    let mut hour = config();
    hour.log_retain = Duration::from_secs(3600);
    let cluster = cluster_with(hour).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 2 {
        assert!(Instant::now() < deadline, ":28732 never reached 2");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    write_n(&writer, &set_id, 3, 6).await;
    let live_a = live(&cluster, A.0, &database).await;
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &live_a,
        "UPDATE _repl_log:1..=4 SET at = time::now() - 2h;",
    )
    .await
    .unwrap();
    writer.retain(&set_id).await.unwrap();
    assert_eq!(
        log_of(&cluster, A, &database).await,
        vec![5, 6],
        "the age limit did not trim by the copy's clock"
    );
    cluster.set_fault(&set_id, B.0, None);
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review L2 / D14: a log past `REPL_LOG_ALERT` entries logs one alert on the
/// retention schedule, not one per run.
#[tokio::test]
async fn the_log_size_alert() {
    let _guard = lock();
    let mut small = config();
    small.log_alert = 5;
    let cluster = cluster_with(small).await;
    let (set_id, database) = commit_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.retain(&set_id).await.unwrap();
    assert_eq!(cluster.log_alerts(), 0, "a log under the limit alerted");
    // Retention trimmed through 3. Nine more entries are past the limit.
    write_n(&writer, &set_id, 5, 12).await;
    writer.retain(&set_id).await.unwrap();
    writer.retain(&set_id).await.unwrap();
    assert_eq!(cluster.log_alerts(), 1, "the alert was not logged once");
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review H14: a log past `REPL_LOG_ALERT_BYTES` logs one alert per set even
/// when its entry count is well below `REPL_LOG_ALERT`.
#[tokio::test]
async fn the_log_size_byte_alert() {
    let _guard = lock();
    let mut small = config();
    small.log_alert = 5_000_000;
    small.log_alert_bytes = 120;
    let cluster = cluster_with(small).await;
    let (set_id, database) = commit_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 1).await;
    writer.retain(&set_id).await.unwrap();
    assert_eq!(cluster.log_alerts(), 0, "a small log alerted on bytes");
    write_n(&writer, &set_id, 2, 8).await;
    writer.retain(&set_id).await.unwrap();
    writer.retain(&set_id).await.unwrap();
    assert_eq!(
        cluster.log_alerts(),
        1,
        "the byte alert was not logged once"
    );
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review L3 / D15: two copies at the same position whose rows match pass
/// the row check. A row edited on :28732 outside the log is found: :28732
/// is `failed` as `divergent` and rebuilt from :28731.
#[tokio::test]
async fn rows_that_differ_are_found_and_rebuilt() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 5).await;
    until_in_sync(&cluster, &set_id, &database, 5).await;
    assert!(
        writer.verify_rows(&set_id).await.unwrap().is_empty(),
        "matching rows were flagged"
    );
    let live_b = live(&cluster, B.0, &database).await;
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &live_b,
        "UPDATE item:1 SET n = 999;",
    )
    .await
    .unwrap();
    let shots = cluster.snapshots();
    assert_eq!(
        writer.verify_rows(&set_id).await.unwrap(),
        vec![B.0.to_string()]
    );
    assert_eq!(cluster.row_mismatches(), 1);
    let deadline = Instant::now() + Duration::from_secs(30);
    while cluster.snapshots() == shots || state(&cluster, &set_id, B.0).await != "in_sync" {
        assert!(Instant::now() < deadline, ":28732 was not rebuilt");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    copies_agree(&cluster, &set_id, &database, 5).await;
    assert!(!rows(&cluster, B, &database).await.contains("999"));
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review H4: a compromised reference copy returning a crafted table name from
/// `INFO FOR DB` must not inject SurrealQL into `maint_raw` on other copies.
#[tokio::test]
async fn verify_rows_ignores_injected_table_name() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    until_in_sync(&cluster, &set_id, &database, 3).await;
    let injected = "_layout_rids⟩ GROUP ALL; DELETE _repl:state; SELECT * FROM ⟨_layout_rids";
    cluster.set_fake_info_db(
        A.0,
        Some(serde_json::json!({
            "tables": {
                "item": "DEFINE TABLE item SCHEMALESS",
                injected: "DEFINE TABLE x SCHEMALESS",
            }
        })),
    );
    let _ = cluster.take_maint_sql(B.0);
    let _ = writer.verify_rows(&set_id).await;
    cluster.set_fake_info_db(A.0, None);
    let sent = cluster.take_maint_sql(B.0);
    assert!(
        !sent.iter().any(|sql| sql.contains("DELETE")),
        "injected DELETE reached healthy copy {0}: {sent:?}",
        B.0
    );
    let live_b = live(&cluster, B.0, &database).await;
    let state_row = raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &live_b,
        "SELECT applied_lsn FROM _repl:state;",
    )
    .await
    .unwrap();
    assert!(
        state_row.contains("applied_lsn"),
        "healthy copy {} lost its _repl:state row: {state_row}",
        B.0
    );
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// review L3 / D15: a copy `failed` for another engine version is rebuilt at
/// the next claim once its version matches again (the rolling upgrade is
/// done). `an_inherited_version_failure_is_left` keeps the versions apart.
#[tokio::test]
async fn a_version_failure_is_rebuilt_once_versions_match() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 3).await;
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    cluster.mark_failed(&set_id, B.0, "version").await.unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 3).await;
    copies_agree(&cluster, &set_id, &database, 3).await;
    drop(next);
    drop_set(&cluster, &database).await;
}

async fn timeout_write(writer: &Writer, set_id: &str, n: i64) -> anyhow::Result<i64> {
    tokio::time::timeout(Duration::from_secs(10), writer.write(set_id, doc(n), "t"))
        .await
        .expect("the write must not hang")
}

/// `ack` 1, as on a search shard: :28731 acks, so the call returns. :28732
/// rejects every body. Repair snapshots once, the same entry is refused again,
/// and the copy is `failed`. Later entries are not sent to it.
#[tokio::test]
async fn late_refusal_after_ack() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyAlways));
    assert_eq!(timeout_write(&writer, &set_id, 3).await.unwrap(), 3);
    until_state(&cluster, &set_id, B.0, "failed").await;
    assert_eq!(cluster.snapshots(), 1);
    let sent = cluster.sends_to(&set_id, B.0);
    write_n(&writer, &set_id, 4, 6).await;
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "entries went to a failed copy"
    );
    assert_eq!(cluster.health(&set_id).await.unwrap(), Health::Yellow);
    drop_set(&cluster, &database).await;
}

/// Catch-up is already on :28732's lane when a late refusal arrives. `finish`
/// must leave the copy `refused`, not put it back `in_sync`.
#[tokio::test]
async fn finish_does_not_revive_a_refused_copy() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    // The repair snapshot waits here, so `finish` of the catch-up already on
    // the lane is what the state check sees.
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectEntrySlow));
    let write4 = spawn_write(&writer, &set_id, 4);
    let on_a = Instant::now() + Duration::from_secs(2);
    while applied(&cluster, A, &database).await < 4 {
        assert!(Instant::now() < on_a, "entry 4 never committed on :28731");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging so catch-up will start");
    let catching = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.catch_up(&set_id).await })
    };
    let queued = Instant::now() + Duration::from_millis(200);
    while !writer.is_catching(&set_id, B.0).await {
        assert!(
            Instant::now() < queued,
            "catch-up was not queued behind the late refusal"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), write4)
            .await
            .expect("write 4 must return on ack 1")
            .unwrap()
            .unwrap(),
        4
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while state(&cluster, &set_id, B.0).await != "refused" {
        assert!(Instant::now() < deadline, ":28732 never became refused");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The catch-up replays the entry :28732 refuses, so it can fail: a real
    // refusal refuses the replay too (M7). Whatever it returns, `finish`
    // must leave the copy `refused`.
    let _ = tokio::time::timeout(Duration::from_secs(15), catching)
        .await
        .expect("catch-up must finish")
        .unwrap();
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "refused",
        "finish revived a refused copy"
    );
    let sent = cluster.sends_to(&set_id, B.0);
    write_n(&writer, &set_id, 5, 6).await;
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "entries went to a refused copy"
    );
    assert_eq!(cluster.health(&set_id).await.unwrap(), Health::Yellow);
    cluster.hold_snapshot_at(None);
    drop_set(&cluster, &database).await;
}

/// An explicit catch-up of a copy that is already `refused` is skipped; the
/// copy is repaired, not replayed.
#[tokio::test]
async fn catch_up_skips_a_refused_copy() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    writer.force_refused(&set_id, B.0).await;
    writer
        .catch_up(&set_id)
        .await
        .expect("refused copies are skipped, not started");
    assert_eq!(state(&cluster, &set_id, B.0).await, "refused");
    assert!(writer.catch_up_reads(&set_id).await.is_empty());
    drop_set(&cluster, &database).await;
}

/// :28731 is `refused`; :28732 is wiped. Catch-up must not replay from the
/// refused copy. The job fails with no source, and there is no snapshot.
#[tokio::test]
async fn catch_up_does_not_read_a_refused_source() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 5).await;
    writer.force_refused(&set_id, A.0).await;
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    writer
        .force_lagging(&set_id, B.0)
        .await
        .expect("mark lagging so catch-up will start");
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("a refused copy must not be a catch-up source");
    assert!(
        format!("{err:#}").contains("no other copy to catch up from"),
        "{err:#}"
    );
    assert!(
        writer.catch_up_reads(&set_id).await.is_empty(),
        "catch-up read a refused copy's log"
    );
    assert_eq!(cluster.snapshots(), 0, "catch-up must not snapshot");
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// recover.md step 4: hole.
// ---------------------------------------------------------------------------

/// The log row at `lsn` on one copy, as text.
async fn log_row(cluster: &Cluster, (node, url): (&str, &str), database: &str, lsn: i64) -> String {
    raw(
        cluster,
        node,
        url,
        NS,
        database,
        &format!("SELECT tag, body FROM _repl_log:{lsn};"),
    )
    .await
    .unwrap()
}

/// The row at `lsn` is an empty entry tagged `hole`.
async fn assert_hole(cluster: &Cluster, copy: (&str, &str), database: &str, lsn: i64) {
    let row = log_row(cluster, copy, database, lsn).await;
    assert!(
        row.contains(HOLE_TAG),
        "{} lsn {lsn} is not a hole: {row}",
        copy.0
    );
    assert!(
        row.contains("statements: []") || row.contains("\"statements\":[]"),
        "{} hole at {lsn} has a body: {row}",
        copy.0
    );
}

/// Write `n` in the background, so a newer lsn can be issued behind it.
fn spawn_write(
    writer: &std::sync::Arc<Writer>,
    set_id: &str,
    n: i64,
) -> tokio::task::JoinHandle<anyhow::Result<i64>> {
    let (writer, set_id) = (writer.clone(), set_id.to_string());
    tokio::spawn(async move { writer.write(&set_id, doc(n), "t").await })
}

/// The result of one `/sql` statement on a copy, as JSON: the only way a test
/// reads a stored object back exactly as the store holds it.
fn sql_json((_, url): (&str, &str), body: &str) -> serde_json::Value {
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "10",
            "-u",
            "venus:venus",
            "-H",
            "Accept: application/json",
            "-H",
            "Content-Type: text/plain",
            "--data-binary",
            body,
            &format!("{url}/sql"),
        ])
        .output()
        .expect("curl");
    let replies: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let result = replies
        .as_array()
        .and_then(|replies| replies.last())
        .and_then(|last| last.get("result"))
        .cloned()
        .expect("the last statement's result");
    match result.as_array() {
        Some(rows) if rows.len() == 1 => rows[0].clone(),
        _ => result,
    }
}

/// Hole: two overlapping writes. Entry 4 is rejected on every copy after
/// entry 5 was issued. An empty `_repl_log` row tagged `hole` takes lsn 4, the
/// newer body commits after it, the rejected body is nowhere, and both copies
/// have a contiguous log.
#[tokio::test]
async fn hole() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, A.0, Some(Fault::RejectBodySlowOnce));
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodySlowOnce));
    let older = spawn_write(&writer, &set_id, 4);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let newer = spawn_write(&writer, &set_id, 5);
    let err = older
        .await
        .unwrap()
        .expect_err("every copy rejected entry 4");
    assert!(format!("{err:#}").contains("rejected the body"), "{err:#}");
    assert_eq!(
        newer.await.unwrap().unwrap(),
        5,
        "the newer body keeps lsn 5"
    );
    for copy in [A, B] {
        assert_eq!(
            log_of(&cluster, copy, &database).await,
            vec![1, 2, 3, 4, 5],
            "{}",
            copy.0
        );
        assert_hole(&cluster, copy, &database, 4).await;
        let rejected = raw(
            &cluster,
            copy.0,
            copy.1,
            NS,
            &database,
            "SELECT * FROM item:4;",
        )
        .await
        .unwrap();
        assert!(
            !rejected.contains("item:4"),
            "{} has the rejected body: {rejected}",
            copy.0
        );
        let landed = raw(
            &cluster,
            copy.0,
            copy.1,
            NS,
            &database,
            "SELECT VALUE n FROM item:5;",
        )
        .await
        .unwrap();
        assert!(landed.contains('5'), "{} lacks entry 5: {landed}", copy.0);
    }
    assert_eq!(writer.write(&set_id, doc(6), "t").await.unwrap(), 6);
    drop_set(&cluster, &database).await;
}

/// Two successors wait behind the same hole and land in issue order.
#[tokio::test]
async fn hole_under_two_successors() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, A.0, Some(Fault::RejectBodySlowOnce));
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodySlowOnce));
    let older = spawn_write(&writer, &set_id, 4);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let second = spawn_write(&writer, &set_id, 5);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let third = spawn_write(&writer, &set_id, 6);
    assert!(older.await.unwrap().is_err());
    assert_eq!(second.await.unwrap().unwrap(), 5);
    assert_eq!(third.await.unwrap().unwrap(), 6);
    for copy in [A, B] {
        assert_eq!(
            log_of(&cluster, copy, &database).await,
            vec![1, 2, 3, 4, 5, 6],
            "{}",
            copy.0
        );
        assert_hole(&cluster, copy, &database, 4).await;
    }
    drop_set(&cluster, &database).await;
}

/// `ack` 1 with :28732 down: :28731 alone rejects entry 4 after entry 5 was
/// issued, so the hole lands on :28731 and entry 5 follows. When :28732 comes
/// back, catch-up replays the hole from the log like any entry, and both copies
/// end the same.
#[tokio::test]
async fn hole_replays_in_catch_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 2).await;
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 3, 3).await;
        // `ack = 1` returns as soon as A commits while B's transport failure
        // marks `lagging` on `settle_late`'s background task.
        until_state(&cluster, &set_id, B.0, "lagging").await;
        cluster.set_fault(&set_id, A.0, Some(Fault::RejectBodySlowOnce));
        let older = spawn_write(&writer, &set_id, 4);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let newer = spawn_write(&writer, &set_id, 5);
        assert!(older.await.unwrap().is_err());
        assert_eq!(newer.await.unwrap().unwrap(), 5);
        assert_hole(&cluster, A, &database, 4).await;
    }
    wait_port(28732);
    writer
        .catch_up(&set_id)
        .await
        .expect("catch-up through the hole");
    assert_hole(&cluster, B, &database, 4).await;
    same_copies(&cluster, &set_id, &database, 5).await;
    drop_set(&cluster, &database).await;
}

/// `ack` 2 with :28732 refused: the older overlapping write is rejected only
/// on :28731, so the hole cannot reach ack. The caller gets that rejection
/// within 1 s; it does not wait for the hole. Entry 5 stays short behind it.
#[tokio::test]
async fn hole_caller_returns_while_a_copy_is_refused() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    writer.force_refused(&set_id, B.0).await;
    cluster.set_fault(&set_id, A.0, Some(Fault::RejectBodySlowOnce));
    let older = spawn_write(&writer, &set_id, 4);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let newer = spawn_write(&writer, &set_id, 5);
    let err = tokio::time::timeout(Duration::from_secs(1), older)
        .await
        .expect("older call must return within 1s")
        .unwrap()
        .expect_err("every copy that was sent entry 4 rejected it");
    assert!(format!("{err:#}").contains("rejected the body"), "{err:#}");
    still_waiting(&newer, Duration::from_millis(500)).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row = raw(
            &cluster,
            A.0,
            A.1,
            NS,
            &database,
            "SELECT tag FROM _repl_log:4;",
        )
        .await
        .unwrap_or_default();
        if row.contains(HOLE_TAG) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "hole never landed on :28731: {row}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_hole(&cluster, A, &database, 4).await;
    newer.abort();
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// recover.md step 5: takeover.
// ---------------------------------------------------------------------------

async fn stored_fence(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> i64 {
    let database = live(cluster, node, database).await;
    let text = raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT VALUE fence FROM ONLY _repl:state;",
    )
    .await
    .unwrap_or_default();
    text.trim()
        .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
        .parse()
        .unwrap_or(0)
}

fn old_entry(fence: i64) -> Entry {
    Entry {
        lsn: 1,
        prev: 0,
        prev_fence: 0,
        fence,
        tag: "old".into(),
        at: "2026-10-07T00:00:00Z".into(),
        body: doc(1),
    }
}

/// Claim stores the new fence on the read set before any data entry. An entry
/// that still carries the old fence is `fenced` and does not advance the position.
#[tokio::test]
async fn fence_first() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let fence = writer.fence();
    assert!(fence > 0, "a claim starts at fence {fence}");
    for copy in [A, B] {
        assert_eq!(
            stored_fence(&cluster, copy, &database).await,
            fence,
            "{} fence was not stored before the first entry",
            copy.0
        );
        assert_eq!(applied(&cluster, copy, &database).await, 0);
    }
    for (node, url) in [A, B] {
        let reply = apply(&cluster, node, url, NS, &database, &old_entry(fence - 1))
            .await
            .unwrap();
        assert_eq!(reply.status, ApplyStatus::Fenced, "{node}");
        assert_eq!(
            applied(&cluster, (node, url), &database).await,
            0,
            "{node} advanced on an old fence"
        );
    }
    assert_eq!(writer.write(&set_id, doc(1), "t").await.unwrap(), 1);
    drop_set(&cluster, &database).await;
}

/// A statement error on `_repl:state` is not applied 0. The next read still
/// sees the copy's real position, so a claim cannot take a lagging copy as
/// the reference because this one "answered" empty.
#[tokio::test]
async fn failed_state_read_is_not_an_empty_copy() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    let fence = writer.fence();
    cluster.fail_next_state(A.0, A.1).await.unwrap();
    let err = repl_state_row(&cluster, A.0, A.1, NS, &database)
        .await
        .expect_err("a thrown state read must be Err, not an empty copy");
    let text = format!("{err:#}");
    assert!(
        !text.contains("does not exist"),
        "a throw is not a missing database: {text}"
    );
    assert!(
        text.contains("state-fail") || text.contains("read state failed"),
        "expected the injected throw, got {text}"
    );
    let row = repl_state_row(&cluster, A.0, A.1, NS, &database)
        .await
        .unwrap()
        .expect("the copy still has a state row");
    assert_eq!(row.0, 3, "a failed read must not report applied 0");
    assert_eq!(row.1, fence, "applied_fence");
    assert_eq!(row.2, fence, "fence");
    drop_set(&cluster, &database).await;
}

/// `ack` 1 takeover reads every reachable copy. :28731 is ahead; a one-shot
/// state-read failure there must not make :28732 the reference. Live writes
/// still return on one commit.
#[tokio::test]
async fn ack_1_claim_reads_every_reachable_copy() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    // With ack = 1, `write_n` returns as soon as :28731 applies 3; wait for
    // :28732 to reach 3 before injecting `DropConnection` for entry 4.
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await != 3 {
        assert!(
            Instant::now() < deadline,
            ":28732 did not apply entry 3 before DropConnection ({})",
            applied(&cluster, B, &database).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state(&cluster, &set_id, B.0).await != "lagging"
        || applied(&cluster, B, &database).await != 3
    {
        assert!(
            Instant::now() < deadline,
            ":28732 took entry 4 or never went lagging (applied {}, state {})",
            applied(&cluster, B, &database).await,
            state(&cluster, &set_id, B.0).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(applied(&cluster, A, &database).await, 4);
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    cluster.set_fault(&set_id, B.0, None);
    cluster.fail_next_state(A.0, A.1).await.unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    assert_eq!(
        stored_fence(&cluster, A, &database).await,
        next.fence(),
        ":28731 was left on the old fence"
    );
    assert_eq!(
        stored_fence(&cluster, B, &database).await,
        next.fence(),
        ":28732 fence"
    );
    assert_eq!(
        applied(&cluster, A, &database).await,
        4,
        "the claim continued from :28732"
    );
    // With ack = 1 and :28731 already at the head, :28732 is filled off the
    // claim (`fill_in_background`, M6/D10), so its position is a background
    // outcome while the claim's own reads/fences above are asserted at once.
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await != 4 {
        assert!(
            Instant::now() < deadline,
            ":28732 was not filled (applied {})",
            applied(&cluster, B, &database).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(next.write(&set_id, doc(5), "t").await.unwrap(), 5);
    drop_set(&cluster, &database).await;
}

/// The writer stops after :28731 commits entry 4 and while the send to :28732
/// is still in flight. The next claim fences both copies, and :28732 either
/// takes 4 under the old fence before that fence write or refuses the late
/// send `fenced` and receives 4 from the fill. The reference's `applied_lsn`
/// does not move (L3).
#[tokio::test]
async fn takeover() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    let old_fence = writer.fence();
    write_n(&writer, &set_id, 1, 3).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await != 3 {
        assert!(
            Instant::now() < deadline,
            ":28732 did not apply entry 3 before HoldSend ({})",
            applied(&cluster, B, &database).await
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cluster.set_fault(&set_id, B.0, Some(Fault::HoldSend));
    let write = spawn_write(&writer, &set_id, 4);
    let deadline = Instant::now() + Duration::from_secs(10);
    while cluster.hold_sends(&set_id, B.0) == 0
        || applied(&cluster, A, &database).await != 4
        || applied(&cluster, B, &database).await != 3
    {
        assert!(
            Instant::now() < deadline,
            "entry 4 was not in flight (:28731 {}, :28732 {}, held {})",
            applied(&cluster, A, &database).await,
            applied(&cluster, B, &database).await,
            cluster.hold_sends(&set_id, B.0)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(write.await.unwrap().unwrap(), 4, "ack 1 returned on :28731");
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "in_sync",
        "the in-flight send was already settled lagging"
    );
    assert!(!writer.is_stopped());
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    let claim = {
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        tokio::spawn(async move { cluster.claim(&set_id, "w2").await })
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    while stored_fence(&cluster, B, &database).await <= old_fence {
        assert!(
            Instant::now() < deadline,
            "the claim never stored the new fence on :28732"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        applied(&cluster, B, &database).await,
        3,
        "the held send landed before the fence"
    );
    cluster.set_fault(&set_id, B.0, None);
    let next = claim.await.unwrap().unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !writer.is_stopped() {
        assert!(
            Instant::now() < deadline,
            "the late send was not refused fenced"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(next.fence() > old_fence);
    assert_eq!(
        stored_fence(&cluster, A, &database).await,
        next.fence(),
        ":28731 fence"
    );
    assert_eq!(
        stored_fence(&cluster, B, &database).await,
        next.fence(),
        ":28732 fence"
    );
    assert_eq!(
        applied(&cluster, A, &database).await,
        4,
        "the fence write moved :28731"
    );
    // With ack = 1 and :28731 already at the head, :28732 is filled off the
    // claim (`fill_in_background`, M6/D10), so its position is a background
    // outcome while the claim's own reads/fences above are asserted at once.
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await != 4 {
        assert!(
            Instant::now() < deadline,
            ":28732 was not filled (applied {})",
            applied(&cluster, B, &database).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        fence_of(&cluster, B, &database).await,
        old_fence,
        ":28732 did not keep the entry's own fence"
    );
    let row = raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "SELECT VALUE fence FROM ONLY _repl_log:4;",
    )
    .await
    .unwrap();
    assert_eq!(
        row.trim()
            .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
            .parse::<i64>()
            .unwrap_or(-1),
        old_fence,
        "entry 4 on :28732: {row}"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(next.write(&set_id, doc(5), "t").await.unwrap(), 5);
    drop_set(&cluster, &database).await;
}

/// The first fill send to :28732 fails, so the claim's fill leaves it at 3.
/// `ack` 1 is met at the head by :28731, so the claim returns without it
/// (review M6, D10), and :28732 is caught up in the background, retried with
/// no write and no probe: the owner recover-5 M4 asks for.
#[tokio::test]
async fn the_claim_fills_a_copy_still_behind() {
    let _guard = lock();
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = cluster_with(slow).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnection));
    assert_eq!(writer.write(&set_id, doc(4), "t").await.unwrap(), 4);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state(&cluster, &set_id, B.0).await != "lagging"
        || applied(&cluster, B, &database).await != 3
    {
        assert!(
            Instant::now() < deadline,
            ":28732 took entry 4 or never went lagging (applied {}, state {})",
            applied(&cluster, B, &database).await,
            state(&cluster, &set_id, B.0).await
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(applied(&cluster, A, &database).await, 4);
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    cluster.set_fault(&set_id, B.0, None);
    // One dropped send: the first pass's fill fails and leaves :28732 at 3.
    // The retry is the recheck, and it has to finish before `claim` returns.
    cluster.set_fault(&set_id, B.0, Some(Fault::DropConnectionSlowOnce));
    let started = Instant::now();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(8),
        "the claim waited out a source, not the recheck: {elapsed:?}"
    );
    until_in_sync(&cluster, &set_id, &database, 4).await;
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "in_sync",
        ":28732 was left lagging"
    );
    assert_eq!(next.write(&set_id, doc(5), "t").await.unwrap(), 5);
    drop_set(&cluster, &database).await;
}

/// `ack` 2. Both copies hold the same tip, but Postgres still calls :28732
/// `lagging`. The claim puts :28732 back in the live stream. :28731 then
/// drops the next write, and that write still commits on :28732 (H4).
#[tokio::test]
async fn copy_at_the_head_is_a_live_target() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    assert_eq!(applied(&cluster, A, &database).await, 3);
    assert_eq!(applied(&cluster, B, &database).await, 3);
    cluster.upsert_copy(&set_id, B.0, "lagging").await.unwrap();
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    let next = std::sync::Arc::new(cluster.claim(&set_id, "w2").await.unwrap().unwrap());
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "in_sync",
        "a copy at the head stayed lagging"
    );
    assert_eq!(applied(&cluster, B, &database).await, 3);
    cluster.set_fault(&set_id, A.0, Some(Fault::DropConnection));
    let write = spawn_write(&next, &set_id, 4);
    let deadline = Instant::now() + Duration::from_secs(15);
    while !log_of(&cluster, B, &database).await.contains(&4) {
        assert!(
            Instant::now() < deadline,
            "the write was not sent to :28732 (state {})",
            state(&cluster, &set_id, B.0).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    cluster.set_fault(&set_id, A.0, None);
    assert_eq!(write.await.unwrap().unwrap(), 4);
    drop_set(&cluster, &database).await;
}

/// Same lsn, different fence: :28732 holds a divergent tip. While the rebuild
/// is held the copy is `failed` and is not the reference. Releasing the
/// snapshot puts the reference's tip back, and the next write lands on both.
#[tokio::test]
async fn a_divergent_tip_is_quarantined() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 4).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:4 SET fence = 0; UPDATE _repl:state SET applied_fence = 0;",
    )
    .await
    .unwrap();
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        async move { cluster.claim(&set_id, "w2").await }
    });
    wait_stage(&cluster, SnapshotStage::L0).await;
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "failed",
        "a divergent tip was not quarantined"
    );
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    cluster.hold_snapshot_at(None);
    let next = claim.await.unwrap().unwrap().unwrap();
    assert_eq!(state(&cluster, &set_id, A.0).await, "in_sync");
    // The claim returns once `ack` copies hold the head; the quarantined copy
    // is rebuilt after it (review M6, D10).
    until_in_sync(&cluster, &set_id, &database, 4).await;
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(next.write(&set_id, doc(5), "t").await.unwrap(), 5);
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4, 5]);
    assert_eq!(log_of(&cluster, B, &database).await, vec![1, 2, 3, 4, 5]);
    drop_set(&cluster, &database).await;
}

const G: (&str, &str) = ("g8000", "http://127.0.0.1:28730");

async fn log_fence_of(
    cluster: &Cluster,
    (node, url): (&str, &str),
    database: &str,
    lsn: i64,
) -> i64 {
    let row = raw(
        cluster,
        node,
        url,
        NS,
        database,
        &format!("SELECT VALUE fence FROM ONLY _repl_log:{lsn};"),
    )
    .await
    .unwrap();
    row.trim()
        .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
        .parse()
        .unwrap_or(-1)
}

/// `ack` 2, three copies. :28731 is `in_sync` at 4. :28732 is `lagging` at 9.
/// The graph copy is `lagging` at 3. The claim's reference is :28732, and the
/// fill of the copy at 3 reads that log. It does not wait on :28731, which has
/// no entry 5 (M2).
#[tokio::test]
async fn the_fill_reads_the_reference() {
    let _guard = lock();
    graph_up();
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = cluster_with(slow).await;
    let set_id = format!("r{}", uuid_ish());
    let database = format!("recover_{}", uuid_ish());
    for ((node, url), zone) in [A, B, G].into_iter().zip(["z1", "z2", "z0"]) {
        cluster
            .upsert_node(node, "search", url, zone, 1, "up")
            .await
            .unwrap();
    }
    cluster
        .upsert_set(&SetRow {
            set_id: set_id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 3,
            ack: 2,
            lease: format!("writer:{set_id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B, G] {
        cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&set_id).await.unwrap();
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 9).await;
    let want: Vec<i64> = (1..=9).collect();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, A, &database).await != want
        || log_of(&cluster, B, &database).await != want
        || log_of(&cluster, G, &database).await != want
    {
        assert!(
            Instant::now() < deadline,
            "the three copies did not share 1..=9"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    let fence3 = log_fence_of(&cluster, B, &database, 3).await;
    let fence4 = log_fence_of(&cluster, B, &database, 4).await;
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &database,
        &format!("DELETE _repl_log:5..=9; UPDATE _repl:state SET applied_lsn = 4, applied_fence = {fence4};"),
    )
    .await
    .unwrap();
    raw(
        &cluster,
        G.0,
        G.1,
        NS,
        &database,
        &format!("DELETE _repl_log:4..=9; UPDATE _repl:state SET applied_lsn = 3, applied_fence = {fence3};"),
    )
    .await
    .unwrap();
    cluster.upsert_copy(&set_id, A.0, "in_sync").await.unwrap();
    cluster.upsert_copy(&set_id, B.0, "lagging").await.unwrap();
    cluster.upsert_copy(&set_id, G.0, "lagging").await.unwrap();
    let started = Instant::now();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "the fill waited on the short in_sync copy ({:?})",
        started.elapsed()
    );
    assert_eq!(
        log_of(&cluster, G, &database).await,
        want,
        "the copy at 3 was not filled to the reference"
    );
    assert_eq!(log_of(&cluster, B, &database).await, want);
    for lsn in 1..=9 {
        assert_eq!(
            log_fence_of(&cluster, G, &database, lsn).await,
            log_fence_of(&cluster, B, &database, lsn).await,
            "lsn {lsn} did not come from :28732"
        );
    }
    assert_eq!(
        log_of(&cluster, A, &database).await,
        want,
        ":28731 was not filled from the reference"
    );
    drop(next);
    for (node, url) in [A, B, G] {
        let _ = remove_database(&cluster, node, url, NS, &database).await;
    }
}

/// `ack` 2. :28732 is `down` and its cached state read would wait forever.
/// The claim returns from :28731 and does not read :28732 (M3).
#[tokio::test]
async fn a_down_node_does_not_hold_the_claim() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    let old = writer.fence();
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    cluster.block_state(B.0, B.1, true).await.unwrap();
    cluster
        .upsert_node(B.0, "search", B.1, "z2", 1, "down")
        .await
        .unwrap();
    let started = Instant::now();
    let claimed = tokio::time::timeout(Duration::from_secs(3), cluster.claim(&set_id, "w2")).await;
    let next = claimed
        .expect("claim hung on the down node")
        .unwrap()
        .expect("claim");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the claim waited on :28732 ({:?})",
        started.elapsed()
    );
    assert_eq!(
        cluster.block_state_hits(B.0, B.1).await.unwrap(),
        0,
        "the down node was read"
    );
    assert_eq!(
        stored_fence(&cluster, A, &database).await,
        next.fence(),
        ":28731 was not the read set"
    );
    assert_eq!(
        stored_fence(&cluster, B, &database).await,
        old,
        "the down node was fenced"
    );
    cluster.block_state(B.0, B.1, false).await.unwrap();
    drop(next);
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// recover.md step 8: a shard is refilled from the commit set.
// ---------------------------------------------------------------------------

/// The graph node (:28730) up and healthy, over a container Docker still
/// reports `unhealthy` (`common::compose_up_wait`).
fn graph_up() {
    common::compose_up(&["surreal-graph"], 120, "graph");
    wait_port(28730);
}

struct Lay {
    db_id: String,
    commit_db: String,
    shards: Vec<(String, String)>,
}

fn lay_item(key: i64, name: &str) -> Item {
    Item {
        key,
        item: format!("item{key}"),
        tag: "job".into(),
        rids: vec![format!("row:{key}")],
        body: Body::new().upsert(&format!("row:{key}"), serde_json::json!({ "name": name })),
        delete: false,
    }
}

fn lay_delete(key: i64) -> Item {
    Item {
        key,
        item: format!("d{key}"),
        tag: "job".into(),
        rids: vec![format!("row:{key}")],
        body: Body::new(),
        delete: true,
    }
}

async fn open_layout(
    cluster: &Cluster,
    shards_n: i32,
    holder: &str,
    owner: Option<std::sync::Arc<dyn Owner>>,
) -> (Layout, Lay) {
    graph_up();
    for ((node, url), (pool, zone)) in [
        (G, ("graph", "z0")),
        (A, ("search", "z1")),
        (B, ("search", "z2")),
    ] {
        cluster
            .upsert_node(node, pool, url, zone, 1, "up")
            .await
            .unwrap();
    }
    let id = uuid_ish();
    let db_id = format!("db{id}");
    let commit_set = format!("{db_id}:commit");
    let commit_db = format!("c{id}");
    let lease = format!("writer:{db_id}");
    cluster
        .upsert_set(&SetRow {
            set_id: commit_set.clone(),
            pool: "graph".into(),
            namespace: NS.into(),
            database: commit_db.clone(),
            copies: 1,
            ack: 1,
            lease: lease.clone(),
        })
        .await
        .unwrap();
    cluster
        .upsert_copy(&commit_set, G.0, "in_sync")
        .await
        .unwrap();
    let mut shards = Vec::new();
    for shard in 0..shards_n {
        let set_id = shard_set_id(&db_id, 1, shard);
        let database = format!("s{id}{shard}");
        cluster
            .upsert_set(&SetRow {
                set_id: set_id.clone(),
                pool: "search".into(),
                namespace: NS.into(),
                database: database.clone(),
                copies: 2,
                ack: 1,
                lease: lease.clone(),
            })
            .await
            .unwrap();
        for (node, _) in [A, B] {
            cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
        }
        shards.push((set_id, database));
    }
    cluster
        .upsert_layout(&LayoutRow {
            db_id: db_id.clone(),
            commit_set,
            epoch: 1,
            shard_count: shards_n,
            shard_count_next: None,
            replica_count: 2,
            shard_ack: 1,
        })
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &db_id, holder, owner)
        .await
        .expect("layout");
    (
        layout,
        Lay {
            db_id,
            commit_db,
            shards,
        },
    )
}

async fn drop_lay(cluster: &Cluster, lay: &Lay) {
    let _ = remove_database(cluster, G.0, G.1, NS, &lay.commit_db).await;
    for (_, database) in &lay.shards {
        for (node, url) in [A, B] {
            let _ = remove_database(cluster, node, url, NS, database).await;
            remove_built(cluster, database, (node, url)).await;
        }
    }
}

async fn cursor_of(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> i64 {
    let database = live(cluster, node, database).await;
    let text = raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT VALUE commit FROM ONLY _layout:cursor;",
    )
    .await
    .unwrap_or_default();
    text.trim()
        .trim_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(0)
}

async fn row_text(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> String {
    let database = live(cluster, node, database).await;
    raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT * FROM row ORDER BY id;",
    )
    .await
    .unwrap_or_default()
}

/// Shard divergent. One copy of shard 1 holds an entry under the old fence.
/// Takeover while that node is paused, one new commit, then resume. The copy
/// is emptied and refilled from the commit set. Its other copy's log is not
/// read, shard 0 is not refilled, and the owner is not called. A copy that is
/// only behind is caught up, and nothing is refilled.
#[tokio::test]
async fn shard_divergent() {
    let _guard = lock();
    let cluster = cluster().await;
    let hooks = recording();
    let (layout, lay) = open_layout(&cluster, 2, "w", Some(hooks.clone() as Arc<dyn Owner>)).await;
    layout
        .write(Body::new(), vec![lay_item(0, "s0"), lay_item(1, "s1")])
        .await
        .expect("first commit");
    let shard0 = lay.shards[0].1.clone();
    let shard1 = lay.shards[1].1.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &shard0).await != log_of(&cluster, A, &shard0).await
        || log_of(&cluster, B, &shard1).await != log_of(&cluster, A, &shard1).await
    {
        assert!(
            Instant::now() < deadline,
            "shard 0 or shard 1 copies did not meet"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tip = *log_of(&cluster, A, &shard1).await.last().unwrap();
    let old_fence = log_fence_of(&cluster, A, &shard1, tip).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &shard1,
        &format!(
            "UPSERT _repl_log:{} CONTENT {{ fence: {old_fence}, tag: 't', body: {{ statements: [] }}, at: time::now() }};
             UPDATE _repl:state SET applied_lsn = {}, applied_fence = {old_fence};
             UPSERT row:extra CONTENT {{ name: 'onlyb' }};",
            tip + 1,
            tip + 1
        ),
    )
    .await
    .unwrap();
    let _paused = Paused::search_1();
    let hooks2 = recording();
    let (layout, _) =
        open_layout_again(&cluster, &lay, "w2", Some(hooks2.clone() as Arc<dyn Owner>)).await;
    let refills = cluster.refills();
    layout
        .write(Body::new(), vec![lay_item(1, "next")])
        .await
        .expect("commit while the divergent copy is paused");
    drop(_paused);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows_a = row_text(&cluster, A, &shard1).await;
        let rows_b = row_text(&cluster, B, &shard1).await;
        let cur_a = cursor_of(&cluster, A, &shard1).await;
        let cur_b = cursor_of(&cluster, B, &shard1).await;
        let synced = state(&cluster, &lay.shards[1].0, B.0).await == "in_sync";
        if rows_a == rows_b && cur_a == cur_b && cur_a > 0 && synced && rows_a.contains("next") {
            assert!(
                !rows_b.contains("onlyb"),
                "the extra row survived: {rows_b}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "shard 1 was not refilled\nA {rows_a}\nB {rows_b}\ncursor {cur_a} {cur_b}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        cluster.refills(),
        refills + 1,
        "shard 0 was refilled, or shard 1 was not"
    );
    // The write while B was paused fanned out a cursor-only entry to shard 0,
    // so B's copy of shard 0 may legitimately catch up from shard 0's log once
    // unpaused; the invariant here is that shard 0 is not refilled (checked
    // above) and divergent shard 1 is refilled without reading its log.
    assert!(
        layout.catch_up_reads(&lay.shards[1].0).await.is_empty(),
        "the other copy's log was read: {:?}",
        layout.catch_up_reads(&lay.shards[1].0).await
    );
    assert_eq!(hooks2.lost.load(Ordering::Relaxed), 0);
    assert_eq!(hooks2.rebuilds.load(Ordering::Relaxed), 0);
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    drop_lay(&cluster, &lay).await;

    // Both copies reachable. The one that is only behind is caught up.
    let (layout, lay) = open_layout(&cluster, 2, "w", Some(hooks.clone() as Arc<dyn Owner>)).await;
    layout
        .write(Body::new(), vec![lay_item(1, "a")])
        .await
        .expect("first");
    layout
        .write(Body::new(), vec![lay_item(1, "b")])
        .await
        .expect("second");
    let database = lay.shards[1].1.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(Instant::now() < deadline, "copies did not meet");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = log_of(&cluster, A, &database).await;
    let tip = *log.last().unwrap();
    let prev = tip - 1;
    let prev_fence = log_fence_of(&cluster, A, &database, prev).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &format!(
            "DELETE _repl_log:{tip}; UPDATE _repl:state SET applied_lsn = {prev}, applied_fence = {prev_fence};"
        ),
    )
    .await
    .unwrap();
    let refills = cluster.refills();
    let (layout, _) = open_layout_again(&cluster, &lay, "behind", None).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(
            Instant::now() < deadline,
            "the behind copy was not caught up"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(cluster.refills(), refills, "a prefix was refilled");
    assert!(
        !layout.catch_up_reads(&lay.shards[1].0).await.is_empty(),
        "catch-up did not read the other copy"
    );
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

/// Shard refused. :28732 fails one body. The write acks on :28731. The refused
/// copy is emptied and refilled from the commit set. :28731 is not rolled back,
/// and its log is not read.
#[tokio::test]
async fn shard_refused() {
    let _guard = lock();
    let cluster = cluster().await;
    let hooks = recording();
    let (layout, lay) = open_layout(&cluster, 2, "w", Some(hooks.clone() as Arc<dyn Owner>)).await;
    layout
        .write(Body::new(), vec![lay_item(1, "first")])
        .await
        .expect("prime");
    let set = lay.shards[1].0.clone();
    let database = lay.shards[1].1.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(Instant::now() < deadline, "copies did not meet");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let floor = applied(&cluster, A, &database).await;
    let refills = cluster.refills();
    cluster.set_fault(&set, B.0, Some(Fault::RejectEntry));
    layout
        .write(Body::new(), vec![lay_item(1, "refused")])
        .await
        .expect("acks on :28731");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows_a = row_text(&cluster, A, &database).await;
        let rows_b = row_text(&cluster, B, &database).await;
        let same_cursor =
            cursor_of(&cluster, A, &database).await == cursor_of(&cluster, B, &database).await;
        if rows_a == rows_b
            && rows_a.contains("refused")
            && same_cursor
            && state(&cluster, &set, B.0).await == "in_sync"
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the refused copy was not refilled\nA {rows_a}\nB {rows_b}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(applied(&cluster, A, &database).await >= floor);
    assert_eq!(cluster.refills(), refills + 1);
    assert!(layout.catch_up_reads(&set).await.is_empty());
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    assert_eq!(hooks.rebuilds.load(Ordering::Relaxed), 0);
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

/// Rebuild. Both copies of a commit set are wiped. The owner is called once.
/// No shard is read.
#[tokio::test]
async fn rebuild() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = commit_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 3).await;
    drop(writer);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    let db_id = set_id.trim_end_matches(":commit");
    let shard = format!("shard{db_id}");
    cluster
        .upsert_set(&SetRow {
            set_id: format!("{db_id}:1:0"),
            pool: "search".into(),
            namespace: NS.into(),
            database: shard.clone(),
            copies: 1,
            ack: 1,
            lease: format!("writer:{set_id}"),
        })
        .await
        .unwrap();
    cluster
        .upsert_copy(&format!("{db_id}:1:0"), A.0, "in_sync")
        .await
        .unwrap();
    cluster.ensure(&format!("{db_id}:1:0")).await.unwrap();
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &shard,
        "UPSERT row:canary CONTENT { name: 'keep' };",
    )
    .await
    .unwrap();
    for (node, url) in [A, B] {
        remove_database(&cluster, node, url, NS, &database)
            .await
            .unwrap();
    }
    let reads = cluster.db_reads(&shard);
    let hooks = recording();
    let _writer = cluster
        .claim_with(&set_id, "w2", Some(hooks.clone() as Arc<dyn Owner>))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hooks.rebuilds.load(Ordering::Relaxed), 1);
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    assert_eq!(cluster.db_reads(&shard), reads, "a shard was read");
    assert_eq!(cluster.snapshots(), 0);
    drop(_writer);
    let _ = remove_database(&cluster, A.0, A.1, NS, &shard).await;
}

/// Queued takeover. Two commits land while both search nodes are paused. The
/// next writer applies them to every shard, in order, from the cursor.
#[tokio::test]
async fn queued_takeover() {
    let _guard = lock();
    let cluster = cluster().await;
    let (layout, lay) = open_layout(&cluster, 2, "w", None).await;
    let paused_a = Paused::search_0();
    let paused_b = Paused::search_1();
    // Over the sockets the writer already holds, each paused copy takes the
    // request and only goes quiet: that is the unknown outcome (C1, D1). The
    // lsn stays occupied and is resent, and the shard write returns at once
    // with the error, so the commit stays queued for the next writer.
    layout
        .write(Body::new(), vec![lay_item(0, "one"), lay_item(1, "one")])
        .await
        .expect("first queued commit");
    layout
        .write(
            Body::new(),
            vec![
                lay_delete(0),
                lay_delete(1),
                lay_item(0, "two"),
                lay_item(1, "two"),
            ],
        )
        .await
        .expect("second queued commit");
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    drop(paused_a);
    drop(paused_b);
    wait_port(28731);
    wait_port(28732);
    let (layout, _) = open_layout_again(&cluster, &lay, "w2", None).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut ready = true;
        for (_, database) in &lay.shards {
            for node in [A, B] {
                let rows = row_text(&cluster, node, database).await;
                let cursor = cursor_of(&cluster, node, database).await;
                if cursor < 2 || !rows.contains("two") || rows.contains("one") {
                    ready = false;
                }
            }
        }
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "queued commits were not applied in order"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

/// Acked copy gone. The entry exists only on :28732. After that node stops,
/// takeover brings :28731 forward from the commit set. `applied_lsn` is not
/// written backwards, and the owner is not called.
#[tokio::test]
async fn acked_copy_gone() {
    let _guard = lock();
    let cluster = cluster().await;
    let hooks = recording();
    let (layout, lay) = open_layout(&cluster, 1, "w", Some(hooks.clone() as Arc<dyn Owner>)).await;
    layout
        .write(Body::new(), vec![lay_item(0, "kept")])
        .await
        .expect("both copies");
    let set = lay.shards[0].0.clone();
    let database = lay.shards[0].1.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(Instant::now() < deadline, "copies did not meet");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let prefix = log_of(&cluster, A, &database).await;
    cluster.set_fault(&set, A.0, Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![lay_item(0, "onlyb")])
        .await
        .expect("acks on :28732");
    let deadline = Instant::now() + Duration::from_secs(10);
    while log_of(&cluster, B, &database).await.len() <= prefix.len() {
        assert!(Instant::now() < deadline, ":28732 did not take the entry");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let floor = applied(&cluster, A, &database).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    let _stopped = Stopped::search_1();
    let hooks2 = recording();
    let (layout, _) =
        open_layout_again(&cluster, &lay, "w2", Some(hooks2.clone() as Arc<dyn Owner>)).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows = row_text(&cluster, A, &database).await;
        let cursor = cursor_of(&cluster, A, &database).await;
        if rows.contains("onlyb") && cursor >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the remaining copy was not brought forward: {rows} cursor {cursor}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = log_of(&cluster, A, &database).await;
    assert!(
        log.starts_with(&prefix),
        "applied_lsn was written backwards: {log:?} prefix {prefix:?}"
    );
    assert!(applied(&cluster, A, &database).await >= floor);
    assert!(layout.catch_up_reads(&set).await.is_empty());
    assert_eq!(hooks2.rebuilds.load(Ordering::Relaxed), 0);
    assert_eq!(hooks2.lost.load(Ordering::Relaxed), 0);
    drop(layout);
    drop(_stopped);
    drop_lay(&cluster, &lay).await;
}

/// No catch-up source. The same writer committed on :28732 only. Stopping that
/// node leaves :28731 with nothing to catch up from. The head is rederived and
/// the commit is applied after the cursor. The owner is not called.
#[tokio::test]
async fn no_catch_up_source() {
    let _guard = lock();
    let cluster = cluster().await;
    let hooks = recording();
    let (layout, lay) = open_layout(&cluster, 1, "w", Some(hooks.clone() as Arc<dyn Owner>)).await;
    layout
        .write(Body::new(), vec![lay_item(0, "kept")])
        .await
        .expect("both copies");
    let set = lay.shards[0].0.clone();
    let database = lay.shards[0].1.clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(Instant::now() < deadline, "copies did not meet");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let prefix = log_of(&cluster, A, &database).await;
    let floor = applied(&cluster, A, &database).await;
    cluster.set_fault(&set, A.0, Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![lay_item(0, "onlyb")])
        .await
        .expect("acks on :28732");
    let _stopped = Stopped::search_1();
    layout
        .catch_up(&set)
        .await
        .expect("no source becomes a replay");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows = row_text(&cluster, A, &database).await;
        let cursor = cursor_of(&cluster, A, &database).await;
        if rows.contains("onlyb") && cursor >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the commit was not applied: {rows} cursor {cursor}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = log_of(&cluster, A, &database).await;
    assert!(log.starts_with(&prefix), "{log:?} {prefix:?}");
    assert!(applied(&cluster, A, &database).await >= floor);
    assert_eq!(hooks.rebuilds.load(Ordering::Relaxed), 0);
    assert_eq!(hooks.lost.load(Ordering::Relaxed), 0);
    drop(layout);
    drop(_stopped);
    drop_lay(&cluster, &lay).await;
}

/// Re-open `lay` on a new holder. The databases are the ones `open_layout` made.
async fn open_layout_again(
    cluster: &Cluster,
    lay: &Lay,
    holder: &str,
    owner: Option<std::sync::Arc<dyn Owner>>,
) -> (Layout, ()) {
    let layout = Layout::open(cluster.clone(), &lay.db_id, holder, owner)
        .await
        .expect("takeover");
    (layout, ())
}

// ---------------------------------------------------------------------------
// recover.md step 9: retention.
// ---------------------------------------------------------------------------

async fn until_applied(cluster: &Cluster, node: (&str, &str), database: &str, lsn: i64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if applied(cluster, node, database).await >= lsn {
            return;
        }
        assert!(Instant::now() < deadline, "{} did not apply {lsn}", node.0);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// After every copy applies 100 entries, each copy deletes through 99 and keeps
/// the floor row. With :28732 down, the entries it lacks stay, and so does the
/// floor row it already applied.
#[tokio::test]
async fn retention() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 100).await;
    until_applied(&cluster, A, &database, 100).await;
    until_applied(&cluster, B, &database, 100).await;
    let before = cluster.trims();
    writer.retain(&set_id).await.expect("retain");
    assert_eq!(
        cluster.trims(),
        before + 2,
        "each copy deletes the applied prefix with one range delete"
    );
    assert_eq!(
        log_of(&cluster, A, &database).await,
        vec![100],
        ":28731 did not keep the floor row"
    );
    assert_eq!(
        log_of(&cluster, B, &database).await,
        vec![100],
        ":28732 did not keep the floor row"
    );
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 101, 110).await;
        until_applied(&cluster, A, &database, 110).await;
        writer.retain(&set_id).await.expect("retain while down");
        assert_eq!(
            log_of(&cluster, A, &database).await,
            (100..=110).collect::<Vec<_>>(),
            "the floor row or an entry :28732 has not applied was trimmed"
        );
    }
    drop_set(&cluster, &database).await;
}

/// `REPL_LOG_RETAIN=50` and :28732 down. The log keeps the newest 50.
/// :28732 returns by snapshot.
#[tokio::test]
async fn retention_cap() {
    let _guard = lock();
    let mut config = config();
    config.log_retain_entries = 50;
    let cluster = cluster_with(config).await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let snapshots = cluster.snapshots();
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 1, 100).await;
        until_applied(&cluster, A, &database, 100).await;
        writer.retain(&set_id).await.expect("retain");
        assert_eq!(
            log_of(&cluster, A, &database).await,
            (51..=100).collect::<Vec<_>>(),
            "the log keeps the newest 50"
        );
    }
    wait_port(28732);
    writer.catch_up(&set_id).await.expect("snapshot catch-up");
    assert!(
        cluster.snapshots() >= snapshots + 1,
        ":28732 was replayed from entry 1"
    );
    assert_eq!(applied(&cluster, B, &database).await, 100);
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(
        rows(&cluster, A, &database).await,
        rows(&cluster, B, &database).await
    );
    drop_set(&cluster, &database).await;
}

/// Stop both search nodes, write, and trim the commit set past the shard
/// cursors: `REPL_LOG_RETAIN` of 0, so the limit passes them (with room to
/// spare, `_layout_commit` keeps the queue after the lowest cursor and the
/// shards replay it instead: review H4). Each shard is refilled from
/// `_layout_item` into empty databases.
/// A doc deleted during the outage is gone, and no `_repl_log` read starts
/// below `L0`.
#[tokio::test]
async fn refill_after_trim() {
    let _guard = lock();
    let mut config = config();
    config.trim_graph = true;
    config.log_retain_entries = 0;
    let cluster = cluster_with(config).await;
    let owner = recording();
    let (layout, lay) =
        open_layout(&cluster, 2, "w", Some(Arc::clone(&owner) as Arc<dyn Owner>)).await;
    layout
        .write(Body::new(), vec![lay_item(0, "keep"), lay_item(1, "drop")])
        .await
        .expect("seed");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut ready = true;
        for (_, database) in &lay.shards {
            for node in [A, B] {
                let rows = row_text(&cluster, node, database).await;
                if database.ends_with('0') && !rows.contains("keep") {
                    ready = false;
                }
                if database.ends_with('1') && !rows.contains("drop") {
                    ready = false;
                }
            }
        }
        if ready {
            break;
        }
        assert!(Instant::now() < deadline, "shards did not take the seed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let refills = cluster.refills();
    {
        let _stop_a = Stopped::search_0();
        let _stop_b = Stopped::search_1();
        cluster.disconnect(A.0).await;
        cluster.disconnect(B.0).await;
        layout
            .write(Body::new(), vec![lay_delete(1)])
            .await
            .expect("delete during the outage");
        layout.retain().await.expect("trim the commit set");
    }
    wait_port(28731);
    wait_port(28732);
    let l0 = applied(&cluster, G, &lay.commit_db).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut ready = true;
        for (index, (_, database)) in lay.shards.iter().enumerate() {
            for node in [A, B] {
                let rows = row_text(&cluster, node, database).await;
                let cursor = cursor_of(&cluster, node, database).await;
                if cursor < l0 || rows.contains("drop") {
                    ready = false;
                }
                if index == 0 && !rows.contains("keep") {
                    ready = false;
                }
            }
        }
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "shards were not refilled from the item table"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        cluster.refills() >= refills + 4,
        "each shard copy was emptied and refilled"
    );
    let commit = format!("{}:commit", lay.db_id);
    let mut sets = vec![commit];
    sets.extend(lay.shards.iter().map(|(set_id, _)| set_id.clone()));
    for set_id in sets {
        for (from, _) in layout.catch_up_reads(&set_id).await {
            assert!(
                from > l0,
                "{set_id} read _repl_log from {from}, below L0 {l0}"
            );
        }
    }
    assert_eq!(owner.rebuilds.load(Ordering::Relaxed), 0);
    assert_eq!(owner.lost.load(Ordering::Relaxed), 0);
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

/// Rows of `row` on `(node, url)`'s live copy of `database`.
async fn row_count(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> i64 {
    let database = live(cluster, node, database).await;
    let text = raw(
        cluster,
        node,
        url,
        NS,
        &database,
        "SELECT VALUE count() FROM row GROUP ALL;",
    )
    .await
    .unwrap_or_default();
    text.trim()
        .trim_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(0)
}

/// scale-audit L14: a refill reads `_layout_item` in two phases, the ids first
/// and then the bodies of the keys the shard holds, so the refill of one shard
/// does not pull every item's body over the socket. 20k item rows with 2 KB
/// bodies on the commit set, half of them shard 0's: the refill of shard 1
/// returns no `body` for an even key, and one for every odd key.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_refill_reads_only_the_shards_item_bodies() {
    let _guard = lock();
    let cluster = cluster().await;
    let (layout, lay) = open_layout(&cluster, 2, "w", None).await;
    let text = "x".repeat(2048);
    for from in (0..20_000).step_by(250) {
        let mut sql = String::new();
        for key in from..from + 250 {
            sql.push_str(&format!(
                "UPSERT _layout_item:{key} CONTENT {{ item: 'item{key}', tag: 'job', rids: ['row:{key}'], body: {{ statements: ['UPSERT row:{key} CONTENT $p0;'], params: {{ p0: {{ text: '{text}' }} }} }}, commit: 1 }};\n"
            ));
        }
        raw(&cluster, G.0, G.1, NS, &lay.commit_db, &sql)
            .await
            .expect("seed the item table");
    }
    let database = lay.shards[1].1.clone();
    layout.refill(1).await.expect("refill shard 1");
    for node in [A, B] {
        let count = row_count(&cluster, node, &database).await;
        assert_eq!(count, 10_000, "{}: shard 1 does not hold its items", node.0);
    }
    assert_eq!(
        row_count(&cluster, A, &lay.shards[0].1).await,
        0,
        "shard 0 was written"
    );
    let keys = cluster.refill_body_keys();
    let even = || keys.iter().copied().filter(|key| key % 2 == 0);
    assert!(
        even().next().is_none(),
        "the refill of shard 1 read the body of {} even keys, e.g. {:?}",
        even().count(),
        even().take(8).collect::<Vec<_>>()
    );
    let odd: std::collections::BTreeSet<i64> =
        keys.iter().copied().filter(|key| key % 2 == 1).collect();
    assert_eq!(
        odd.len(),
        10_000,
        "the refill did not read every odd key's body"
    );
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

/// Stop :28732, trim, and claim again once it is back. The floor row is still
/// on :28731, so :28732 is caught up. Nothing is refilled.
#[tokio::test]
async fn trimmed_shard_is_caught_up() {
    let _guard = lock();
    let mut config = config();
    config.retain_log = true;
    let cluster = cluster_with(config).await;
    let (layout, lay) = open_layout(&cluster, 2, "w", None).await;
    layout
        .write(Body::new(), vec![lay_item(0, "one")])
        .await
        .expect("first");
    layout
        .write(Body::new(), vec![lay_item(0, "two")])
        .await
        .expect("second");
    let (set_id, database) = lay.shards[0].clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(Instant::now() < deadline, "shard 0 copies did not meet");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let floor = *log_of(&cluster, A, &database).await.last().unwrap();
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        layout
            .write(Body::new(), vec![lay_item(0, "three")])
            .await
            .expect("while :28732 is down");
        until_applied(&cluster, A, &database, floor + 1).await;
        layout.retain_set(&set_id).await.expect("retain");
        let kept = log_of(&cluster, A, &database).await;
        assert_eq!(
            kept.first().copied(),
            Some(floor),
            ":28731 did not keep the floor row and drop what is below it: {kept:?}"
        );
    }
    wait_port(28732);
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    let refills = cluster.refills();
    let (layout, _) = open_layout_again(&cluster, &lay, "w2", None).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let caught_up = applied(&cluster, B, &database).await
            >= applied(&cluster, A, &database).await
            && applied(&cluster, A, &database).await > floor;
        let synced = state(&cluster, &set_id, B.0).await == "in_sync";
        let rows = row_text(&cluster, B, &database).await;
        if caught_up && synced && rows.contains("three") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the trimmed copy was not caught up\nA applied {} log {:?}\nB applied {} log {:?}\n{rows}\n{}",
            applied(&cluster, A, &database).await,
            log_of(&cluster, A, &database).await,
            applied(&cluster, B, &database).await,
            log_of(&cluster, B, &database).await,
            state(&cluster, &set_id, B.0).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(cluster.refills(), refills, "a behind copy was refilled");
    assert_eq!(
        row_text(&cluster, A, &database).await,
        row_text(&cluster, B, &database).await
    );
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

/// A refilled copy keeps a checkpoint at the lsn it was aligned to. After one
/// missed write, the next claim catches it up. It is not `failed`.
#[tokio::test]
async fn refilled_shard_is_caught_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (layout, lay) = open_layout(&cluster, 2, "w", None).await;
    layout
        .write(Body::new(), vec![lay_item(1, "s1")])
        .await
        .expect("first commit");
    let (set_id, database) = lay.shards[1].clone();
    let deadline = Instant::now() + Duration::from_secs(15);
    while log_of(&cluster, B, &database).await != log_of(&cluster, A, &database).await {
        assert!(Instant::now() < deadline, "shard 1 copies did not meet");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tip = *log_of(&cluster, A, &database).await.last().unwrap();
    let old_fence = log_fence_of(&cluster, A, &database, tip).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &format!(
            "UPSERT _repl_log:{} CONTENT {{ fence: {old_fence}, tag: 't', body: {{ statements: [] }}, at: time::now() }};
             UPDATE _repl:state SET applied_lsn = {}, applied_fence = {old_fence};
             UPSERT row:extra CONTENT {{ name: 'onlyb' }};",
            tip + 1,
            tip + 1
        ),
    )
    .await
    .unwrap();
    let _paused = Paused::search_1();
    let (layout, _) = open_layout_again(&cluster, &lay, "w2", None).await;
    layout
        .write(Body::new(), vec![lay_item(1, "next")])
        .await
        .expect("commit while the divergent copy is paused");
    drop(_paused);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows_b = row_text(&cluster, B, &database).await;
        let synced = state(&cluster, &set_id, B.0).await == "in_sync";
        if synced && rows_b.contains("next") && !rows_b.contains("onlyb") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "shard 1 was not refilled: {rows_b}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let aligned = applied(&cluster, B, &database).await;
    let tag = log_tag(&cluster, B, &database, aligned).await;
    assert!(
        tag.contains(BASE_TAG),
        "refill did not write a checkpoint at {aligned}: {tag}"
    );
    let refills = cluster.refills();
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        layout
            .write(Body::new(), vec![lay_item(1, "after")])
            .await
            .expect("one write while the refilled copy is down");
        until_applied(&cluster, A, &database, aligned + 1).await;
    }
    wait_port(28732);
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", lay.db_id))
        .await
        .unwrap();
    let (layout, _) = open_layout_again(&cluster, &lay, "w3", None).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let rows_b = row_text(&cluster, B, &database).await;
        let synced = state(&cluster, &set_id, B.0).await == "in_sync";
        if synced && rows_b.contains("after") && !rows_b.contains("onlyb") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the refilled copy was not caught up: {rows_b} {}",
            state(&cluster, &set_id, B.0).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        cluster.refills(),
        refills,
        "the checkpoint copy was refilled again"
    );
    assert_ne!(state(&cluster, &set_id, B.0).await, "failed");
    drop(layout);
    drop_lay(&cluster, &lay).await;
}

#[tokio::test]
async fn stopped_copy_during_inflight_write_is_lagging_not_hole() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 3).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyAlways));
    let older = spawn_write(&writer, &set_id, 4);
    let stopped = Stopped::search_0();
    let newer = spawn_write(&writer, &set_id, 5);
    let _ = tokio::time::timeout(Duration::from_secs(3), older).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), newer).await;
    let st_a = state(&cluster, &set_id, A.0).await;
    assert_ne!(st_a, "refused", "stopped copy must not be marked refused");
    drop(stopped);
    wait_port(28731);
    let tag_a = log_tag(&cluster, A, &database, 4).await;
    assert_ne!(tag_a, "hole", "A must not have a hole at lsn 4");
    let tag_b = log_tag(&cluster, B, &database, 4).await;
    assert_ne!(tag_b, "hole", "B must not have a hole at lsn 4");
    drop_set(&cluster, &database).await;
}

/// C3 / E14: after the lease moves to a new writer, `force_lagging` from the
/// old writer leaves `repl_copy.state` at `in_sync`.
#[tokio::test]
async fn fenced_writer_force_lagging_leaves_copy_in_sync() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let old = cluster.claim(&set_id, "old").await.unwrap().unwrap();
    write_n(&old, &set_id, 1, 1).await;
    old.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    let next = cluster.claim(&set_id, "next").await.unwrap().unwrap();
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    let _ = old.force_lagging(&set_id, B.0).await;
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "in_sync",
        "old writer overwrote in_sync with lagging after lease moved"
    );
    drop(old);
    drop(next);
    drop_set(&cluster, &database).await;
}

/// review H2: a write whose copies cannot take the entry (paused copy = unknown
/// outcome) fails after `MAX_UNCOMMITTED_RESENDS` rounds instead of wedging
/// forever, rolls the head back, clears the occupied gate, marks the copy that
/// kept timing out `refused`, and lets the set's next write proceed.
#[tokio::test]
async fn uncommitted_write_bounds_occupied_wait_and_refuses_timed_out_copy() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyAlways));
    let paused = Paused::search_0();
    let err = tokio::time::timeout(
        Duration::from_secs(60),
        writer.write(
            &set_id,
            Body::new().statement("UPSERT row:3 SET n = 3;").unwrap(),
            "t",
        ),
    )
    .await
    .expect("bounded occupied wait must return within 60 s")
    .expect_err("write with no committing copy must fail after N resends");
    assert!(
        format!("{err:#}").contains("did not commit after 3 resend rounds"),
        "unexpected error: {err:#}"
    );
    assert_eq!(
        state(&cluster, &set_id, A.0).await,
        "refused",
        "copy that timed out on every resend round must be marked refused"
    );
    assert_eq!(
        writer.writer_head(&set_id).await,
        2,
        "head must roll back when the uncommitted tip fails"
    );
    cluster.set_fault(&set_id, B.0, None);
    drop(paused);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if state(&cluster, &set_id, A.0).await == "in_sync" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "refused copy did not return to in_sync via ladder without takeover: {}",
            state(&cluster, &set_id, A.0).await
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let next = writer
        .write(
            &set_id,
            Body::new().statement("UPSERT row:3 SET n = 4;").unwrap(),
            "t",
        )
        .await
        .expect("next write must proceed once occupied gate is cleared");
    assert_eq!(next, 3);
    until_applied(&cluster, A, &database, 3).await;
    until_applied(&cluster, B, &database, 3).await;
    drop_set(&cluster, &database).await;
}

#[tokio::test]
async fn node_ids_sort_numerically() {
    let _guard = lock();
    let cluster = cluster().await;
    let pool_name = "search".to_string();
    let set_id = format!("order_set_{}", uuid_ish());
    let database = format!("order_db_{}", uuid_ish());
    cluster
        .upsert_node("10", &pool_name, "http://127.0.0.1:28731", "z1", 1, "up")
        .await
        .unwrap();
    cluster
        .upsert_node("2", &pool_name, "http://127.0.0.1:28732", "z2", 1, "up")
        .await
        .unwrap();
    cluster
        .upsert_node(
            "n_alpha",
            &pool_name,
            "http://127.0.0.1:28733",
            "z3",
            1,
            "up",
        )
        .await
        .unwrap();
    cluster
        .upsert_set(&SetRow {
            set_id: set_id.clone(),
            pool: pool_name.clone(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 3,
            ack: 1,
            lease: set_id.clone(),
        })
        .await
        .unwrap();
    for node in ["10", "2", "n_alpha"] {
        cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
    }

    let copy_ids: Vec<String> = cluster
        .copies(&set_id)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.node_id)
        .collect();
    assert_eq!(copy_ids, vec!["2", "10", "n_alpha"]);

    let all_nodes: Vec<String> = cluster
        .nodes()
        .await
        .unwrap()
        .into_iter()
        .map(|(id, _, _)| id)
        .filter(|id| matches!(id.as_str(), "2" | "10" | "n_alpha"))
        .collect();
    assert_eq!(all_nodes, vec!["2", "10", "n_alpha"]);
}

/// review H5: a `_repl_log` row on the source whose body is `DELETE _repl:state;`
/// is refused by catch-up before it reaches the target; the target keeps its
/// `_repl:state` row and the job ends as a refusal.
#[tokio::test]
async fn planted_delete_repl_state_is_refused_by_catch_up() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 1).await;
    until_applied(&cluster, A, &database, 1).await;
    until_applied(&cluster, B, &database, 1).await;
    let fence = writer.fence();

    // Lag B so lsn 2 lands only on A.
    writer.force_lagging(&set_id, B.0).await.unwrap();
    write_n(&writer, &set_id, 2, 2).await;
    until_applied(&cluster, A, &database, 2).await;

    // Replace `_repl_log:2` on source A with a poisoned `DELETE _repl:state;` body.
    let db_a = live(&cluster, A.0, &database).await;
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &db_a,
        &format!(
            "UPSERT _repl_log:2 CONTENT {{ fence: {fence}, tag: 't', body: {{ statements: ['DELETE _repl:state;'], params: {{}} }}, digest: '', at: time::now() }};"
        ),
    )
    .await
    .unwrap();

    // Run catch-up for lagging B from source A.
    let err = writer
        .catch_up(&set_id)
        .await
        .expect_err("catch-up of a poisoned _repl_log row must end as a refusal");
    assert!(
        format!("{err:#}").contains("_repl"),
        "expected reserved-table refusal, got: {err:#}"
    );

    let b_lsn = applied(&cluster, B, &database).await;
    let b_fence = fence_of(&cluster, B, &database).await;
    assert_eq!(b_lsn, 1, "target must keep its _repl:state row");
    assert!(b_fence >= fence, "target must keep its _repl:state fence");
    drop(writer);
    drop_set(&cluster, &database).await;
}

/// A copy reporting a hostile fence near `i64::MAX` fails the claim without
/// raising `repl_lease.fence`, so a later holder can still claim after expiry.
#[tokio::test]
async fn hostile_stored_fence_does_not_brick_lease() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let lease = format!("writer:{set_id}");

    let w1 = cluster.claim(&set_id, "w1").await.unwrap().unwrap();
    w1.write(&set_id, doc(1), "t").await.unwrap();
    let initial_fence = w1.fence();
    w1.stop_renew();
    drop(w1);
    cluster.expire_lease(&lease).await.unwrap();

    cluster.set_fault(
        &set_id,
        B.0,
        Some(Fault::StateFence(9_223_372_036_854_775_806)),
    );
    let err = cluster
        .claim(&set_id, "w2")
        .await
        .err()
        .expect("claim must fail on hostile stored fence");
    let msg = format!("{err:#}");
    assert!(
        msg.contains(B.0) && msg.contains("9223372036854775806"),
        "expected error naming copy and stored fence, got: {msg}"
    );

    let lease_fence = cluster.lease_fence(&lease).await.unwrap().unwrap();
    assert!(
        lease_fence < initial_fence + 100,
        "repl_lease.fence jumped to {lease_fence} (initial {initial_fence})"
    );

    cluster.set_fault(&set_id, B.0, None);
    cluster.expire_lease(&lease).await.unwrap();
    let w3 = cluster
        .claim(&set_id, "w3")
        .await
        .expect("second holder should claim after expire_lease")
        .expect("lease should be claimable");
    assert!(w3.fence() < i64::MAX / 2);
    drop(w3);
    drop_set(&cluster, &database).await;
}

/// A copy whose `applied_lsn` keeps changing on every fence re-read is treated
/// as unseen after `REPL_DOWN_MS` so the claim returns within `REPL_DOWN_MS + 1 s`.
#[tokio::test]
async fn moving_applied_lsn_does_not_hold_claim_forever() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let lease = format!("writer:{set_id}");

    let w1 = cluster.claim(&set_id, "w1").await.unwrap().unwrap();
    w1.write(&set_id, doc(1), "t").await.unwrap();
    w1.stop_renew();
    drop(w1);
    cluster.expire_lease(&lease).await.unwrap();

    cluster.set_fault(&set_id, B.0, Some(Fault::StateMovingLsn));
    let bound = cluster.config().down + Duration::from_secs(1);
    let started = std::time::Instant::now();
    let w2 = tokio::time::timeout(bound, cluster.claim(&set_id, "w2"))
        .await
        .expect("claim must return within REPL_DOWN_MS + 1s")
        .expect("claim must succeed with remaining copy")
        .expect("lease should be claimed");
    assert!(
        started.elapsed() <= bound,
        "claim took {:?}, exceeding {:?}",
        started.elapsed(),
        bound
    );

    cluster.set_fault(&set_id, B.0, None);
    drop(w2);
    drop_set(&cluster, &database).await;
}

/// review L10: after a copy is rebuilt and switches to a `__f<fence>` database
/// and its old database is dropped, `Cluster::ensure` (called at every
/// `Layout::open`) must ensure each copy's live database and never recreate the
/// set's base database name on the switched node.
#[tokio::test]
async fn ensure_does_not_recreate_old_database_after_switch() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let first = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&first, &set_id, 1, 5).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 5 {
        assert!(Instant::now() < deadline, ":28732 never reached 5");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.stop_renew();
    drop(first);
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    let live_b_before = live(&cluster, B.0, &database).await;
    raw(&cluster, B.0, B.1, NS, &live_b_before, "DELETE item;")
        .await
        .unwrap();
    cluster
        .mark_failed(&set_id, B.0, "divergent")
        .await
        .unwrap();
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 5).await;

    let live_b = live(&cluster, B.0, &database).await;
    assert_ne!(
        live_b, database,
        ":28732 should have switched to a new database after rebuild"
    );

    // Drop the old base database on B and confirm it is absent from INFO FOR NS.
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    let ns_before = raw(&cluster, B.0, B.1, NS, &live_b, "INFO FOR NS;")
        .await
        .unwrap();
    assert!(
        !ns_before.contains(&format!("{database}: ")),
        "old database {database} still present after REMOVE DATABASE: {ns_before}"
    );

    // Re-running ensure (as Layout::open does via ensure_one) must not recreate
    // the old base database name on B.
    cluster.ensure(&set_id).await.unwrap();

    let ns_after = raw(&cluster, B.0, B.1, NS, &live_b, "INFO FOR NS;")
        .await
        .unwrap();
    assert!(
        !ns_after.contains(&format!("{database}: ")),
        "Cluster::ensure recreated the old database {database} on :28732 after switch to {live_b}: {ns_after}"
    );
    assert!(
        ns_after.contains(&format!("{live_b}: ")),
        "live database {live_b} missing on :28732 after ensure: {ns_after}"
    );

    drop(next);
    drop_set(&cluster, &database).await;
}

/// scale-audit L19: `store::node_database` returned the copy that sorts first
/// on a node, whatever its state, and the monitor's probe read `_repl:state`
/// there only. With a `joining` copy whose database does not exist yet ahead
/// of an `in_sync` copy in sort order, the probe read the missing database,
/// counted its "does not exist" as healthy, and never read the live one. The
/// probe reads an `in_sync` copy's database whenever the node has one, and
/// the first copy in sort order again when none is `in_sync`. `db_reads`
/// names the database each probe read.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn probe_reads_an_in_sync_copy_not_a_missing_database() {
    let _guard = lock();
    let cluster = cluster().await;
    // A node row of this test's own, on :28731's URL: `node_database` chooses
    // among its copies only, not among the sets other tests left on n28731.
    let node = "l19_node";
    cluster
        .upsert_node(node, "search", A.1, "z1", 1, "up")
        .await
        .unwrap();
    let suffix = uuid_ish();
    let first = format!("l19_a_{suffix}");
    let second = format!("l19_b_{suffix}");
    let missing = format!("l19_missing_{suffix}");
    let live = format!("l19_live_{suffix}");
    let row = |set_id: &str, database: &str| SetRow {
        set_id: set_id.to_string(),
        pool: "search".into(),
        namespace: NS.into(),
        database: database.to_string(),
        copies: 1,
        ack: 1,
        lease: format!("writer:{set_id}"),
    };
    cluster.upsert_set(&row(&first, &missing)).await.unwrap();
    // As placement adds one (step 12): a `joining` copy with no database
    // behind it yet. Nothing ensures it here.
    cluster.upsert_copy(&first, node, "joining").await.unwrap();
    cluster.upsert_set(&row(&second, &live)).await.unwrap();
    cluster.upsert_copy(&second, node, "in_sync").await.unwrap();
    cluster.ensure(&second).await.unwrap();
    let ns = raw(&cluster, A.0, A.1, NS, &live, "INFO FOR NS;")
        .await
        .unwrap();
    assert!(
        !ns.contains(&format!("{missing}: ")),
        "the joining copy's database {missing} exists on :28731: {ns}"
    );
    assert!(
        ns.contains(&format!("{live}: ")),
        "the in_sync copy's database {live} is missing on :28731: {ns}"
    );

    let missing_before = cluster.db_reads(&missing);
    let live_before = cluster.db_reads(&live);
    let monitor = Monitor::start(cluster.clone(), "l19-probe")
        .await
        .expect("monitor");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !monitor.holds() {
        assert!(
            Instant::now() < deadline,
            "the monitor never took lease `monitor`"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while cluster.db_reads(&live) == live_before {
        assert!(
            Instant::now() < deadline,
            "the probe never read the in_sync copy's database {live}: {} reads of the joining copy's {missing}",
            cluster.db_reads(&missing) - missing_before
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        cluster.db_reads(&missing),
        missing_before,
        "the probe read the joining copy's missing database {missing} while {live} was in_sync"
    );

    // No `in_sync` copy on the node: the first copy in sort order again.
    cluster.upsert_copy(&second, node, "lagging").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while cluster.db_reads(&missing) == missing_before {
        assert!(
            Instant::now() < deadline,
            "the probe never read {missing} once no copy was in_sync"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    monitor.shutdown().await;
    remove_database(&cluster, A.0, A.1, NS, &live)
        .await
        .unwrap();
}

async fn seed_log_range(
    cluster: &Cluster,
    node: (&str, &str),
    database: &str,
    from: i64,
    to: i64,
    fence: i64,
    body_pad: &str,
    batch: i64,
) {
    let mut start = from;
    while start <= to {
        let end = (start + batch - 1).min(to);
        let mut rows = String::from("INSERT INTO _repl_log [");
        for lsn in start..=end {
            if lsn > start {
                rows.push(',');
            }
            rows.push_str(&format!(
                "{{id:_repl_log:{lsn},fence:{fence},tag:'t{lsn}',body:{{p:'{body_pad}'}},digest:'d{lsn}',at:time::now()}}"
            ));
        }
        rows.push_str("];");
        raw(cluster, node.0, node.1, NS, database, &rows)
            .await
            .unwrap();
        start = end + 1;
    }
}

/// review H12: a divergent copy on a 2,000-entry (10 KB each) commit set has
/// one extra entry on B under an older fence. `report_lost` pages only the
/// divergent tail instead of scanning from lsn 1, calls `lost` once with that
/// tag, and the rebuild finishes under 2 s.
#[tokio::test]
async fn report_lost_pages_only_the_divergent_tail() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = commit_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 1).await;
    let fence = fence_of(&cluster, A, &database).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);

    let pad = "x".repeat(10_000);
    seed_log_range(&cluster, A, &database, 2, 2_000, fence, &pad, 100).await;
    seed_log_range(&cluster, B, &database, 2, 2_000, fence, &pad, 100).await;
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &database,
        &format!("UPDATE _repl:state SET applied_lsn = 2000, applied_fence = {fence};"),
    )
    .await
    .unwrap();
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        "UPDATE _repl_log:2000 SET fence = 0, tag = 'only-on-b';
         UPDATE _repl:state SET applied_lsn = 2000, applied_fence = 0;",
    )
    .await
    .unwrap();

    let hooks = recording();
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    let started = Instant::now();
    let claim = tokio::spawn({
        let cluster = cluster.clone();
        let set_id = set_id.clone();
        let owner = Arc::clone(&hooks) as Arc<dyn Owner>;
        async move { cluster.claim_with(&set_id, "w2", Some(owner)).await }
    });
    wait_stage(&cluster, SnapshotStage::Export).await;
    let at_export = started.elapsed();
    assert_eq!(
        hooks.lost.load(Ordering::Relaxed),
        1,
        "lost was not called once"
    );
    assert_eq!(
        hooks.tags.lock().unwrap().clone(),
        vec![vec!["only-on-b".to_string()]]
    );
    cluster.hold_snapshot_at(None);
    let w2 = claim.await.unwrap().unwrap().unwrap();
    until_in_sync(&cluster, &set_id, &database, 2_000).await;
    let elapsed = started.elapsed();
    eprintln!(
        "H12 report_lost_pages_only_the_divergent_tail: at_export = {at_export:?}, rebuild = {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "rebuild took {elapsed:?}, expected < 15s"
    );
    drop(w2);
    drop_set(&cluster, &database).await;
}

/// review H12: on a 20,000-entry history where B misses the last entry,
/// `cluster.claim` checks the tip row first instead of reading `_repl_log:1..=tip`
/// whole, finishing under 300 ms.
#[tokio::test]
async fn claim_on_large_history_checks_tip_first() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = commit_set(&cluster, 2).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 1).await;
    let fence = fence_of(&cluster, A, &database).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);

    seed_log_range(&cluster, A, &database, 2, 20_000, fence, "{}", 1_000).await;
    seed_log_range(&cluster, B, &database, 2, 19_999, fence, "{}", 1_000).await;
    raw(
        &cluster,
        A.0,
        A.1,
        NS,
        &database,
        &format!(
            "UPDATE _repl_log:20000 SET body = (SELECT VALUE body FROM ONLY _repl_log:1), digest = (SELECT VALUE digest FROM ONLY _repl_log:1);
             UPDATE _repl:state SET applied_lsn = 20000, applied_fence = {fence};"
        ),
    )
    .await
    .unwrap();
    raw(
        &cluster,
        B.0,
        B.1,
        NS,
        &database,
        &format!("UPDATE _repl:state SET applied_lsn = 19999, applied_fence = {fence};"),
    )
    .await
    .unwrap();

    let started = Instant::now();
    let w2 = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let elapsed = started.elapsed();
    eprintln!("H12 claim_on_large_history_checks_tip_first: claim elapsed = {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(300),
        "claim took {elapsed:?}, expected < 300ms"
    );
    drop(w2);
    drop_set(&cluster, &database).await;
}

/// review H13 (E4): 20 entries of ~3.9 MiB each (total ~78 MiB, over the 64 MiB
/// WebSocket message cap) with B lagging. `catch_up` pages by bytes under
/// `REPL_CATCHUP_BYTES` so B reaches `in_sync` within 30 s instead of resetting
/// the source connection.
#[tokio::test]
async fn catch_up_pages_large_entries_by_bytes() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    writer.force_lagging(&set_id, B.0).await.unwrap();

    let pad = "x".repeat(3_900_000);
    for i in 1..=20 {
        let body = Body::new().upsert(
            &format!("item:{i}"),
            serde_json::json!({ "n": i, "pad": &pad }),
        );
        writer
            .write(&set_id, body, &format!("big-{i}"))
            .await
            .unwrap();
    }
    until_applied(&cluster, A, &database, 20).await;

    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(30), writer.catch_up(&set_id))
        .await
        .expect("catch_up timed out after 30 s")
        .expect("catch_up failed on large entries");
    let elapsed = started.elapsed();
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(applied(&cluster, B, &database).await, 20);
    let reads = writer.catch_up_reads(&set_id).await;
    assert!(
        reads.len() > 1,
        "expected byte-paged catch-up reads, got {reads:?}"
    );
    eprintln!(
        "H13 catch_up_pages_large_entries_by_bytes: elapsed = {elapsed:?}, reads = {reads:?}"
    );
    drop(writer);
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// scale-audit M24: the common point of a live `divergent` reply is taken
// against the copy the rebuild exports from, never one that is behind or
// down, and a commit set's extra tail always reaches `lost`.
// ---------------------------------------------------------------------------

/// `ack` 2, three copies: :28731, :28732 and the graph node. A commit set,
/// so a rebuild reports its extra tail to `lost`. The graph container is
/// started here (as `the_fill_reads_the_reference` does).
async fn three_copy_commit_set(cluster: &Cluster) -> (String, String) {
    graph_up();
    wait_port(28730);
    let db_id = format!("d{}", uuid_ish());
    let set_id = format!("{db_id}:commit");
    let database = format!("recover_{}", uuid_ish());
    cluster
        .upsert_layout(&LayoutRow {
            db_id: db_id.clone(),
            commit_set: set_id.clone(),
            epoch: 1,
            shard_count: 1,
            shard_count_next: None,
            replica_count: 2,
            shard_ack: 1,
        })
        .await
        .unwrap();
    for ((node, url), zone) in [A, B, G].into_iter().zip(["z1", "z2", "z0"]) {
        cluster
            .upsert_node(node, "search", url, zone, 1, "up")
            .await
            .unwrap();
    }
    cluster
        .upsert_set(&SetRow {
            set_id: set_id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 3,
            ack: 2,
            lease: format!("writer:{set_id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B, G] {
        cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&set_id).await.unwrap();
    (set_id, database)
}

struct Divergent {
    set_id: String,
    database: String,
    writer: Arc<Writer>,
    hooks: Arc<Rec>,
    /// The write of 6. The graph copy answers it `divergent` once its hold
    /// is released.
    write: tokio::task::JoinHandle<anyhow::Result<i64>>,
    /// :28732, stopped while the set is in use (`None` when it keeps answering).
    stopped: Option<Stopped>,
}

/// scale-audit M24. Both copies the claim reads are `in_sync` at 5. The graph
/// copy, paused at the claim, holds an extra entry 6 under another fence.
/// After the claim :28732 is put back to 2 (the writer's memory follows) and
/// marked `down`, as the monitor does for a node that just stopped answering;
/// `stop_b` also stops its container. :28731 loses the reply to the write of
/// 6, so it is `lagging` in memory; the graph copy's reply is held until
/// then. Released by the caller, it answers `divergent`: the rebuild that
/// follows must take its common point from the copy it exports from (:28731,
/// at 5), not from the copy that is behind and `down`.
async fn live_divergent_over_a_down_copy(cluster: &Cluster, stop_b: bool) -> Divergent {
    let (set_id, database) = three_copy_commit_set(cluster).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 5).await;
    let fence2 = log_fence_of(cluster, B, &database, 2).await;
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    raw(
        cluster,
        G.0,
        G.1,
        NS,
        &database,
        "UPSERT _repl_log:6 CONTENT { fence: 0, tag: 'only-g', body: { statements: [] }, at: time::now() };
         UPDATE _repl:state SET applied_lsn = 6, applied_fence = 0;",
    )
    .await
    .unwrap();
    let hooks = recording();
    let next = {
        let _paused = Paused::service("surreal-graph");
        cluster
            .claim_with(&set_id, "w2", Some(Arc::clone(&hooks) as Arc<dyn Owner>))
            .await
            .unwrap()
            .unwrap()
    };
    raw(
        cluster,
        B.0,
        B.1,
        NS,
        &database,
        &format!(
            "DELETE _repl_log:3..=5;
             UPDATE _repl:state SET applied_lsn = 2, applied_fence = {fence2};"
        ),
    )
    .await
    .unwrap();
    next.stale_applied(&set_id, B.0, 2).await;
    next.force_down(&[B.0]);
    cluster.set_fault(&set_id, A.0, Some(Fault::DropReplyOnce));
    cluster.set_fault(&set_id, G.0, Some(Fault::HoldSend));
    let stopped = if stop_b {
        Some(Stopped::search_1())
    } else {
        None
    };
    let writer = Arc::new(next);
    let write = tokio::spawn({
        let writer = Arc::clone(&writer);
        let set_id = set_id.clone();
        async move { writer.write(&set_id, doc(6), "t").await }
    });
    // :28731 lost its reply (it is `lagging` in memory) and the graph copy's
    // send waits in the hold.
    let deadline = Instant::now() + Duration::from_secs(20);
    while state(cluster, &set_id, A.0).await != "lagging" || cluster.hold_sends(&set_id, G.0) == 0 {
        assert!(
            Instant::now() < deadline,
            "the write did not reach :28731 and the graph copy"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Divergent {
        set_id,
        database,
        writer,
        hooks,
        write,
        stopped,
    }
}

/// The write of 6 returns once the rebuilt graph copy holds it, and that
/// copy is `in_sync`. :28732 is started again and the set is removed.
async fn divergent_ends(cluster: &Cluster, d: Divergent) {
    let Divergent {
        set_id,
        database,
        writer,
        write,
        stopped,
        ..
    } = d;
    let reached = tokio::time::timeout(Duration::from_secs(60), write)
        .await
        .expect("the write of 6 did not return")
        .expect("the write task panicked");
    assert_eq!(reached.expect("the write of 6 failed"), 6);
    let deadline = Instant::now() + Duration::from_secs(20);
    while state(cluster, &set_id, G.0).await != "in_sync" {
        assert!(
            Instant::now() < deadline,
            "the graph copy did not come back in sync"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(writer);
    drop(stopped);
    for (node, url) in [A, B, G] {
        let _ = remove_database(cluster, node, url, NS, &database).await;
    }
    drop_set(cluster, &database).await;
    remove_built(cluster, &database, G).await;
}

/// scale-audit M24 (behind copy). The copy the claim read at 5 is `down` in
/// the writer and behind (2), and it is the only other `in_sync` copy in
/// memory when the graph copy answers `divergent`. The rebuild's common
/// point is the most advanced copy's position (5): `lost` receives entry 6's
/// tag alone, not the tags of 3..=5, which the set already acked.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_behind_copy_does_not_lower_the_common_point() {
    let _guard = lock();
    let cluster = cluster().await;
    let d = live_divergent_over_a_down_copy(&cluster, false).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    cluster.set_fault(&d.set_id, G.0, None);
    wait_stage(&cluster, SnapshotStage::Export).await;
    assert_eq!(
        d.hooks.lost.load(Ordering::Relaxed),
        1,
        "lost was not called once"
    );
    assert_eq!(
        d.hooks.tags.lock().unwrap().clone(),
        vec![vec!["only-g".to_string()]],
        "lost received tags the set had already acked"
    );
    // scale-audit M22: this tail is a `Writer::write` entry on a set no
    // `Layout` wrote (no `_layout_commit` table): it names no item.
    assert_eq!(
        d.hooks.items.lock().unwrap().clone(),
        vec![Vec::<String>::new()],
        "a tail without layout commits named items"
    );
    assert!(
        log_tag(&cluster, G, &d.database, 6)
            .await
            .contains("only-g"),
        "the extra entry was removed before lost"
    );
    cluster.hold_snapshot_at(None);
    divergent_ends(&cluster, d).await;
}

/// scale-audit M24 (down copy). The same, with the behind copy's node
/// stopped, so a common point read against it fails. The rebuild, whose
/// source is the copy at 5, still reaches `lost` before the divergent
/// database goes: it never completes silently without it.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_down_copy_does_not_skip_lost() {
    let _guard = lock();
    let cluster = cluster().await;
    let d = live_divergent_over_a_down_copy(&cluster, true).await;
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    cluster.set_fault(&d.set_id, G.0, None);
    wait_stage(&cluster, SnapshotStage::Export).await;
    assert_eq!(
        d.hooks.lost.load(Ordering::Relaxed),
        1,
        "the rebuild skipped the extra tail: lost was not called"
    );
    assert_eq!(
        d.hooks.tags.lock().unwrap().clone(),
        vec![vec!["only-g".to_string()]],
        "lost received tags the set had already acked"
    );
    cluster.hold_snapshot_at(None);
    divergent_ends(&cluster, d).await;
}

/// scale-audit M22 (D16). The discarded tail's commits name items in
/// `_layout_commit` on the divergent copy: `lost` receives them beside the
/// tags, in lsn order, so an owner that re-derives by item (Venus: a
/// document at git HEAD) has the ids to re-run, not only the job tags. The
/// shape of `a_behind_copy_does_not_lower_the_common_point`, with entry 6
/// naming two items, one of them a delete.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn lost_hands_over_the_items_of_the_discarded_tail() {
    let _guard = lock();
    let cluster = cluster().await;
    let d = live_divergent_over_a_down_copy(&cluster, false).await;
    // The divergent copy's entry 6 is a layout commit naming two items, as
    // `Layout::write` records it (`_layout_commit`, layout.rs `push_manifest`).
    raw(
        &cluster,
        G.0,
        G.1,
        NS,
        &d.database,
        "DEFINE TABLE IF NOT EXISTS _layout_commit SCHEMAFULL;
         DEFINE FIELD IF NOT EXISTS items ON _layout_commit FLEXIBLE TYPE array;
         DEFINE FIELD IF NOT EXISTS fence ON _layout_commit TYPE option<int>;
         UPSERT _layout_commit:6 CONTENT { items: [
           { key: 1, item: 'doc-six', tag: 'only-g', rids: [], delete: false },
           { key: 2, item: 'doc-seven', tag: 'only-g', rids: [], delete: true }
         ], fence: 0 };",
    )
    .await
    .unwrap();
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    cluster.set_fault(&d.set_id, G.0, None);
    wait_stage(&cluster, SnapshotStage::Export).await;
    assert_eq!(
        d.hooks.lost.load(Ordering::Relaxed),
        1,
        "lost was not called once"
    );
    assert_eq!(
        d.hooks.tags.lock().unwrap().clone(),
        vec![vec!["only-g".to_string()]],
        "the tags"
    );
    assert_eq!(
        d.hooks.items.lock().unwrap().clone(),
        vec![vec!["doc-six".to_string(), "doc-seven".to_string()]],
        "lost did not receive the items of _layout_commit:6"
    );
    cluster.hold_snapshot_at(None);
    divergent_ends(&cluster, d).await;
}

// ---------------------------------------------------------------------------
// scale-audit M25: a rederive of the head needs the claim's quorum and
// compares the logs; one copy's unacknowledged tip is not the head.
// ---------------------------------------------------------------------------

/// `ack` 2, three plain copies: :28731, :28732 and the graph node, placed as
/// `the_fill_reads_the_reference` places them. Neither a shard nor a commit
/// set.
async fn three_copy_plain_set(cluster: &Cluster) -> (String, String) {
    graph_up();
    wait_port(28730);
    let id = format!("r{}", uuid_ish());
    let database = format!("recover_{}", uuid_ish());
    for ((node, url), zone) in [A, B, G].into_iter().zip(["z1", "z2", "z0"]) {
        cluster
            .upsert_node(node, "search", url, zone, 1, "up")
            .await
            .unwrap();
    }
    cluster
        .upsert_set(&SetRow {
            set_id: id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 3,
            ack: 2,
            lease: format!("writer:{id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B, G] {
        cluster.upsert_copy(&id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&id).await.unwrap();
    (id, database)
}

/// An unacknowledged entry `lsn` under an older fence (0) on the graph copy,
/// as a writer that lost its lease left it; its position follows.
async fn unacked_tip_on_graph(cluster: &Cluster, database: &str, lsn: i64) {
    raw(
        cluster,
        G.0,
        G.1,
        NS,
        database,
        &format!(
            "UPSERT _repl_log:{lsn} CONTENT {{ fence: 0, tag: 'only-g', body: {{ statements: [] }}, at: time::now() }};
             UPDATE _repl:state SET applied_lsn = {lsn}, applied_fence = 0;",
        ),
    )
    .await
    .unwrap();
}

/// The graph copy is `in_sync` again at `head` with the acked history: the
/// rebuild that follows a `failed` copy snapshots :28731 over it, into a
/// database of another name. Returns that live name.
async fn wait_graph_rebuilt(cluster: &Cluster, set_id: &str, database: &str, head: i64) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let live_g = live(cluster, G.0, database).await;
        if state(cluster, set_id, G.0).await == "in_sync"
            && applied(cluster, G, database).await == head
            && log_fence_of(cluster, G, &live_g, 10).await > 0
        {
            return live_g;
        }
        assert!(
            Instant::now() < deadline,
            "the graph copy was not rebuilt to {head}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// scale-audit M25 (the Flow). `ack` 2, three copies. :28731 and :28732 hold
/// the acked lsn 10. The graph copy holds an unacknowledged 11 under an older
/// fence, on another history (its row 10 is under fence 0 too). Two writes
/// overlap and the older fails on transport on every copy while the newer lsn
/// is issued, so `rederive_head` runs. The acked pair is paused (unreachable:
/// its state reads time out) and only the graph copy answers. One copy is not
/// `read_set_need(2, 3) = 2`: the head stays where the write left it and the
/// copy is not `in_sync`. The rederive runs again on the next use of the set;
/// with the pair answering, the tips differ, the logs are compared, the graph
/// copy's tail is extra: the head is the pair's 10 and that copy is `failed`,
/// then rebuilt from :28731. Entry 12 waits in a hold throughout, so no copy
/// judges it before the assertions.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_rederive_waits_for_a_quorum_and_compares_the_logs() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = three_copy_plain_set(&cluster).await;
    let writer = Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 10).await;
    let fence10 = log_fence_of(&cluster, A, &database, 10).await;
    raw(
        &cluster,
        G.0,
        G.1,
        NS,
        &database,
        "UPDATE _repl_log:10 SET fence = 0;",
    )
    .await
    .unwrap();
    unacked_tip_on_graph(&cluster, &database, 11).await;
    let paused_a = Paused::search_0();
    let paused_b = Paused::search_1();
    for (node, _) in [A, B, G] {
        cluster.set_fault(&set_id, node, Some(Fault::DropConnectionSlowOnce));
    }
    let older = spawn_write(&writer, &set_id, 11);
    // The once-faults are taken by now; what follows waits in the hold.
    tokio::time::sleep(Duration::from_millis(100)).await;
    for (node, _) in [A, B, G] {
        cluster.set_fault(&set_id, node, Some(Fault::HoldSend));
    }
    let newer = spawn_write(&writer, &set_id, 12);
    tokio::time::timeout(Duration::from_secs(20), older)
        .await
        .expect("the write of 11 did not return")
        .expect("the write task panicked")
        .expect_err("the write of 11 reached a copy");
    assert_eq!(
        writer.writer_head(&set_id).await,
        12,
        "the rederive moved the head to the one copy that answered"
    );
    assert_ne!(
        state(&cluster, &set_id, G.0).await,
        "in_sync",
        "one answering copy was promoted to in_sync"
    );
    // The acked pair answers again: the pending rederive runs on the next use.
    // (No read of :28731 or :28732 until they are unpaused: it would hang.)
    drop(paused_a);
    drop(paused_b);
    assert_eq!(
        applied(&cluster, A, &database).await,
        10,
        ":28731 was written to while paused"
    );
    writer.catch_up(&set_id).await.expect("catch-up");
    assert_eq!(
        writer.writer_head(&set_id).await,
        10,
        "the head is not the acked pair's tip"
    );
    assert_eq!(state(&cluster, &set_id, A.0).await, "in_sync");
    assert_eq!(state(&cluster, &set_id, B.0).await, "in_sync");
    assert_eq!(
        state(&cluster, &set_id, G.0).await,
        "failed",
        "the copy whose tail disagrees with the logs was not failed"
    );
    assert_eq!(
        reason(&cluster, &set_id, G.0).await.as_deref(),
        Some("divergent"),
        "why the graph copy is failed"
    );
    assert_eq!(
        log_fence_of(&cluster, A, &database, 10).await,
        fence10,
        ":28731's acked history was touched"
    );
    assert_eq!(
        log_of(&cluster, A, &database).await,
        (1..=10).collect::<Vec<_>>()
    );
    // Entry 12 goes out now: every copy is at 10, so it is a gap and the
    // write fails; the failed graph copy is rebuilt from :28731 meanwhile.
    for (node, _) in [A, B, G] {
        cluster.set_fault(&set_id, node, None);
    }
    tokio::time::timeout(Duration::from_secs(60), newer)
        .await
        .expect("the write of 12 did not return")
        .expect("the write task panicked")
        .expect_err("the write of 12 landed");
    let live_g = wait_graph_rebuilt(&cluster, &set_id, &database, 10).await;
    assert_eq!(
        log_fence_of(&cluster, G, &live_g, 10).await,
        fence10,
        "the graph copy kept its other history"
    );
    assert_eq!(
        log_of(&cluster, G, &database).await,
        (1..=10).collect::<Vec<_>>()
    );
    assert_eq!(writer.writer_head(&set_id).await, 10);
    drop(writer);
    drop_set_on_three(&cluster, &database).await;
}

/// scale-audit M25 (`lagging` copy). The same trigger with the acked pair
/// `down`, so the graph copy is the only target: its transport error makes it
/// `lagging` before `rederive_head` reads it, while :28731 and :28732 answer
/// `in_sync` at 10. The graph copy holds an unacknowledged 11 under fence 0 on
/// the shared history, so only its state keeps it from winning. The head is
/// the acked pair's tip: `reference_of` leaves a `lagging` copy out while
/// enough others answer. Released, entry 12 finds the graph copy `divergent`
/// (another fence at its 11), which fails and rebuilds it.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_lagging_copy_with_a_higher_tip_does_not_define_the_head() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = three_copy_plain_set(&cluster).await;
    let writer = Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    write_n(&writer, &set_id, 1, 10).await;
    let fence10 = log_fence_of(&cluster, A, &database, 10).await;
    unacked_tip_on_graph(&cluster, &database, 11).await;
    writer.force_down(&[A.0, B.0]);
    cluster.set_fault(&set_id, G.0, Some(Fault::DropConnectionSlowOnce));
    let older = spawn_write(&writer, &set_id, 11);
    tokio::time::sleep(Duration::from_millis(100)).await;
    cluster.set_fault(&set_id, G.0, Some(Fault::HoldSend));
    let newer = spawn_write(&writer, &set_id, 12);
    tokio::time::timeout(Duration::from_secs(20), older)
        .await
        .expect("the write of 11 did not return")
        .expect("the write task panicked")
        .expect_err("the write of 11 reached a copy");
    assert_eq!(
        writer.writer_head(&set_id).await,
        10,
        "the rederive took the lagging copy's higher tip for the head"
    );
    assert_eq!(
        state(&cluster, &set_id, G.0).await,
        "lagging",
        "the lagging copy was promoted"
    );
    assert_eq!(applied(&cluster, A, &database).await, 10);
    assert_eq!(applied(&cluster, B, &database).await, 10);
    writer.force_down(&[]);
    cluster.set_fault(&set_id, G.0, None);
    tokio::time::timeout(Duration::from_secs(60), newer)
        .await
        .expect("the write of 12 did not return")
        .expect("the write task panicked")
        .expect_err("the write of 12 landed");
    let live_g = wait_graph_rebuilt(&cluster, &set_id, &database, 10).await;
    assert_eq!(
        log_fence_of(&cluster, G, &live_g, 10).await,
        fence10,
        "the graph copy was not rebuilt from the acked pair"
    );
    assert_eq!(writer.writer_head(&set_id).await, 10);
    drop(writer);
    drop_set_on_three(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// scale-audit H18 (D13): an empty copy of a long set starts from a snapshot.
// ---------------------------------------------------------------------------

/// The backlog of the two tests below: two `REPL_CATCHUP_BATCH` windows and
/// one entry, so the source is more than one batch ahead of an empty copy.
fn long_head() -> i64 {
    2 * i64::from(config().catchup_batch) + 1
}

/// Drop a plain set's databases on :28731, :28732 and the graph node.
async fn drop_set_on_three(cluster: &Cluster, database: &str) {
    drop_set(cluster, database).await;
    for (node, url) in [G] {
        let _ = remove_database(cluster, node, url, NS, database).await;
        remove_built(cluster, database, (node, url)).await;
    }
}

/// scale-audit H18 (D13): a `joining` copy of a set whose source is past 0
/// starts from a snapshot of the source instead of a replay of the whole log:
/// one export and import (one snapshot, under the node's build cap), then a
/// catch-up that reads only `L0 + 1..=head`, while `_repl_log:1` is still
/// retained. The backlog is 1001 entries. The same backlog replayed entry by
/// entry (:28732, a copy past 0 that missed it) is the reference: the
/// snapshot path finishes in a fraction of that time.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_joining_copy_starts_from_a_snapshot() {
    let _guard = lock();
    graph_up();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    cluster
        .upsert_node(G.0, "search", G.1, "z0", 1, "up")
        .await
        .unwrap();
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let batch = i64::from(cluster.config().catchup_batch);
    let head = long_head();
    // :28732 holds entry 1, then misses 2..=head while stopped: a copy past
    // 0 still replays what it missed.
    write_n(&writer, &set_id, 1, 1).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, B, &database).await < 1 {
        assert!(Instant::now() < deadline, ":28732 never reached 1");
        let _ = writer.catch_up(&set_id).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 2, head).await;
    }
    wait_port(28732);
    let started = Instant::now();
    writer.catch_up(&set_id).await.expect("catch-up");
    let replay = started.elapsed();
    let reads = writer.catch_up_reads(&set_id).await;
    assert_eq!(
        reads,
        vec![(2, batch + 1), (batch + 2, head)],
        "a copy past 0 replays what it missed: {reads:?}"
    );
    assert_eq!(cluster.snapshots(), 0, "a copy past 0 does not snapshot");
    assert_eq!(
        applied(&cluster, B, &database).await,
        head,
        ":28732 position"
    );

    // A `joining` copy on the graph node, as placement adds one (step 12):
    // its row is `joining` and no database is behind it. The next claim
    // fills it off the claim. Every snapshot is held at `L0` from here on.
    cluster.upsert_copy(&set_id, G.0, "joining").await.unwrap();
    writer.stop_renew();
    cluster
        .expire_lease(&format!("writer:{set_id}"))
        .await
        .unwrap();
    drop(writer);
    cluster.hold_snapshots(true);
    let writer = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while cluster.snapshots_waiting() == 0 && applied(&cluster, G, &database).await == 0 {
        assert!(
            Instant::now() < deadline,
            "the joining copy neither snapshotted nor replayed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reads = writer.catch_up_reads(&set_id).await;
    assert_eq!(
        cluster.snapshots(),
        1,
        "a joining copy of a set past 0 starts from a snapshot, not a replay of the log: reads {reads:?}"
    );
    assert_eq!(
        cluster.builds_running(G.0),
        1,
        "one build slot on the joining node"
    );
    // The source moves past `L0` while the snapshot is held: the catch-up
    // after it starts at `L0 + 1`.
    let l0 = applied(&cluster, A, &database).await;
    write_n(&writer, &set_id, head + 1, head + 5).await;
    cluster.hold_snapshots(false);
    let started = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(60);
    while state(&cluster, &set_id, G.0).await != "in_sync"
        || applied(&cluster, G, &database).await < head + 5
    {
        assert!(Instant::now() < deadline, "the joining copy never finished");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let snapshot = started.elapsed();
    eprintln!(
        "H18 a_joining_copy_starts_from_a_snapshot: replay of {} entries {replay:?}; snapshot at L0 {l0} then replay of 5 {snapshot:?}",
        head - 1
    );
    let reads = writer.catch_up_reads(&set_id).await;
    assert_eq!(
        reads,
        vec![(l0 + 1, head + 5)],
        "the catch-up starts at L0 + 1: {reads:?}"
    );
    assert_eq!(
        applied(&cluster, G, &database).await,
        head + 5,
        "the joining copy's position"
    );
    let want: Vec<i64> = (1..=head + 5).collect();
    let log = log_ids(
        &cluster,
        G.0,
        G.1,
        NS,
        &live(&cluster, G.0, &database).await,
        1,
        head + 10,
    )
    .await
    .unwrap();
    assert_eq!(log, want, "the snapshot did not carry the log");
    assert_eq!(
        rows(&cluster, G, &database).await,
        rows(&cluster, A, &database).await,
        "rows differ"
    );
    assert_eq!(
        cluster.builds_peak(G.0),
        1,
        "one build at a time on the joining node"
    );
    assert!(
        snapshot < replay,
        "the snapshot path took {snapshot:?}, the replay of the same backlog {replay:?}"
    );
    drop(writer);
    drop_set_on_three(&cluster, &database).await;
}

/// scale-audit H18 (D13): a copy wiped while the log still starts at 1 and
/// more than `REPL_CATCHUP_BATCH` entries behind is brought back by a
/// snapshot too. A short one (`wiped_log_kept`: six entries) still replays
/// from 1, and a copy past 0 still replays while the log holds its rows.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_wiped_copy_of_a_long_set_starts_from_a_snapshot() {
    let _guard = lock();
    wait_port(28732);
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let head = long_head();
    write_n(&writer, &set_id, 1, head).await;
    // `ack` 1 returns on the fastest copy: :28731, the source, must hold
    // every entry before :28732 is wiped.
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(&cluster, A, &database).await < head {
        assert!(Instant::now() < deadline, ":28731 never reached {head}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    remove_database(&cluster, B.0, B.1, NS, &database)
        .await
        .unwrap();
    write_n(&writer, &set_id, head + 1, head + 1).await;
    until_in_sync(&cluster, &set_id, &database, head + 1).await;
    let reads = writer.catch_up_reads(&set_id).await;
    assert_eq!(
        cluster.snapshots(),
        1,
        "an empty copy more than a batch behind starts from a snapshot, not a replay from 1: reads {reads:?}"
    );
    assert!(
        reads.iter().all(|(from, _)| *from > head),
        "nothing at or below the head was replayed: {reads:?}"
    );
    copies_agree(&cluster, &set_id, &database, head + 1).await;
    drop(writer);
    drop_set(&cluster, &database).await;
}

// ---------------------------------------------------------------------------
// scale-audit M23: a late `divergent` reply on a commit set.
// ---------------------------------------------------------------------------

/// Why `node`'s copy is `failed`, once Postgres says so. `lagging` on the way
/// is the bug: a late `divergent` only lagged the copy, for a probe to find
/// the other history later. So is a copy that stays as it was: not behind, so
/// `settle_late` did nothing at all with the reply.
async fn until_failed(cluster: &Cluster, set_id: &str, node: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let seen = state(cluster, set_id, node).await;
        if seen == "failed" {
            return reason(cluster, set_id, node).await.unwrap_or_default();
        }
        assert_ne!(
            seen, "lagging",
            "M23: a late `divergent` only lagged {node}"
        );
        assert!(
            Instant::now() < deadline,
            "M23: {node} stayed `{seen}`: its late `divergent` was dropped"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// scale-audit M23. `ack` 2, three copies at 10. The graph copy's entry 10 is
/// put under the previous fence by hand: an unacked entry of a writer that
/// missed the takeover, with the copy `in_sync` in Postgres and in the writer.
/// Its send of 11 is held, :28731 and :28732 commit, the write returns 11 and
/// hands the graph copy's reply to `settle_late`. Released by the caller, the
/// copy answers `divergent`. With `ahead` the copy also holds an unacked 11
/// under the old fence and the writer's memory of it is at 11: the copy is
/// not behind the lsn. The rebuild is held at `L0`, so the copy is still
/// `failed` when the caller asserts.
async fn late_divergent(cluster: &Cluster, ahead: bool) -> (String, String, Writer, i64) {
    let (set_id, database) = three_copy_commit_set(cluster).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 10).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while applied(cluster, G, &database).await < 10 {
        assert!(Instant::now() < deadline, "the graph copy never reached 10");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let fence = log_fence_of(cluster, A, &database, 10).await;
    let old_fence = fence - 1;
    let (held, extra) = if ahead {
        (
            11,
            format!(
                "UPSERT _repl_log:11 CONTENT {{ fence: {old_fence}, tag: 'unacked', body: {{ statements: [] }}, digest: 'unacked', at: time::now() }};"
            ),
        )
    } else {
        (10, String::new())
    };
    raw(
        cluster,
        G.0,
        G.1,
        NS,
        &database,
        &format!(
            "UPDATE _repl_log:10 SET fence = {old_fence};
             {extra}
             UPDATE _repl:state SET applied_lsn = {held}, applied_fence = {old_fence};"
        ),
    )
    .await
    .unwrap();
    if ahead {
        writer.stale_applied(&set_id, G.0, 11).await;
    }
    assert_eq!(state(cluster, &set_id, G.0).await, "in_sync");
    cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    cluster.set_fault(&set_id, G.0, Some(Fault::HoldSend));
    let lsn = writer
        .write(&set_id, doc(11), "t")
        .await
        .expect("the write of 11 returns on the two copies that answer");
    assert_eq!(lsn, 11);
    let deadline = Instant::now() + Duration::from_secs(10);
    while cluster.hold_sends(&set_id, G.0) == 0 {
        assert!(
            Instant::now() < deadline,
            "the graph copy's send was not held"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cluster.set_fault(&set_id, G.0, None);
    (set_id, database, writer, fence)
}

/// The rebuild finishes: the graph copy is `in_sync` at 11 with the history
/// of :28731 (entries 10 and 11 under the writer's fence, no unacked entry)
/// and its rows. The set is removed.
async fn late_divergent_ends(
    cluster: &Cluster,
    set_id: &str,
    database: &str,
    writer: Writer,
    fence: i64,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while state(cluster, set_id, G.0).await != "in_sync" || applied(cluster, G, database).await < 11
    {
        assert!(
            Instant::now() < deadline,
            "M23: the rebuilt graph copy did not come back in sync"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let live = live(cluster, G.0, database).await;
    for lsn in [10, 11] {
        assert_eq!(
            log_fence_of(cluster, G, &live, lsn).await,
            fence,
            "M23: entry {lsn} of the rebuilt copy"
        );
    }
    let tag = log_tag(cluster, G, database, 11).await;
    assert_eq!(
        tag.trim().trim_matches(|c| c == '\'' || c == '"'),
        "t",
        "M23: the tag of 11 on the rebuilt copy"
    );
    assert_eq!(
        rows(cluster, G, database).await,
        rows(cluster, A, database).await,
        "rows differ"
    );
    drop(writer);
    drop_set_on_three(cluster, database).await;
}

/// scale-audit M23 (the copy behind the lsn). The graph copy is `in_sync` at
/// 10 in the writer when its late `divergent` for 11 arrives. It is `failed`
/// with reason `divergent` at once, never `lagging`, and a rebuild starts
/// from the copies at 11; the copy ends `in_sync` at 11 with their history.
/// Before the change it went `lagging`: the other history stayed on a copy a
/// probe would catch up, and nothing rebuilt it.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_late_divergent_reply_fails_a_copy_behind_the_lsn() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database, writer, fence) = late_divergent(&cluster, false).await;
    assert_eq!(
        until_failed(&cluster, &set_id, G.0).await,
        "divergent",
        "M23: the reason"
    );
    wait_stage(&cluster, SnapshotStage::L0).await;
    assert_eq!(cluster.snapshots(), 1, "M23: one rebuild started");
    cluster.hold_snapshot_at(None);
    late_divergent_ends(&cluster, &set_id, &database, writer, fence).await;
}

/// scale-audit M23 (the copy not behind the lsn). The graph copy holds two
/// unacked entries, 10 and 11, under the old fence, and the writer's memory
/// of it is at 11: `copy.applied < lsn` is false, so before the change the
/// late `divergent` did nothing at all and the copy stayed `in_sync`, serving
/// the discarded history to readers that ask for 11. Now it is `failed` with
/// reason `divergent` at once and rebuilt, as a copy behind the lsn is.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_late_divergent_reply_fails_a_copy_not_behind_the_lsn() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database, writer, fence) = late_divergent(&cluster, true).await;
    assert_eq!(
        until_failed(&cluster, &set_id, G.0).await,
        "divergent",
        "M23: the reason"
    );
    wait_stage(&cluster, SnapshotStage::L0).await;
    assert_eq!(cluster.snapshots(), 1, "M23: one rebuild started");
    cluster.hold_snapshot_at(None);
    late_divergent_ends(&cluster, &set_id, &database, writer, fence).await;
}

/// scale-audit M13. The body rule runs once per entry, at `Writer::write`:
/// every copy's send used to run it again on the same text. The log row's
/// `body` is derived on the server from the bound parameters and reads back
/// as the body that was sent. And the reply of a guarded write is measured
/// with the builder's `RETURN NONE` and without it: SurrealDB 2.7.0 reports a
/// transaction's value, not the results of the statements inside it, so the
/// guarded write's reply is a few dozen bytes either way (the rows come back
/// only for a body that runs outside the transaction, as a refill's or a
/// replay's does through `run_body`).
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_guarded_write_reply_does_not_echo_the_body() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 2).await;
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    // Eight rows of 64 KiB: 512 KiB of parameters.
    let text = "x".repeat(64 * 1024);
    let mut body = Body::new();
    for i in 0..8 {
        body = body.upsert(
            &format!("item:{i}"),
            serde_json::json!({ "n": i, "text": text }),
        );
    }
    let bytes = 8 * 64 * 1024;
    let runs_before = cluster.accept_sql_calls();
    let text_before = cluster.reply_text_bytes();
    let results_before = cluster.reply_results();
    let lsn = writer
        .write(&set_id, body.clone(), "t")
        .await
        .expect("write");
    assert_eq!(lsn, 1);
    let reply = cluster.reply_text_bytes() - text_before;
    let results = cluster.reply_results() - results_before;
    let runs = cluster.accept_sql_calls() - runs_before;
    eprintln!(
        "M13: one guarded write of a {bytes}-byte body to two copies, RETURN NONE: {reply} bytes of reply in {results} results; the body rule ran {runs} times"
    );
    assert_eq!(
        runs, 1,
        "the body rule ran once per copy, not once per entry"
    );
    assert!(
        reply < 4096,
        "the reply echoed the body: {reply} bytes for a {bytes}-byte body"
    );
    assert!(
        results < 8,
        "a transaction reports its value, not one result per statement: {results} results"
    );
    until_in_sync(&cluster, &set_id, &database, 1).await;
    for (node, url) in [A, B] {
        let held = raw(
            &cluster,
            node,
            url,
            NS,
            &database,
            "SELECT count() FROM item GROUP ALL;",
        )
        .await
        .unwrap();
        assert!(held.contains('8'), "{node}: {held}");
    }
    // The log row carries the statements and the parameters, though the
    // request bound each parameter once.
    let logged = sql_json(
        B,
        &format!("USE NS {NS} DB `{database}`; SELECT VALUE body FROM ONLY _repl_log:1;"),
    );
    let read_back = Body::from_logged(&logged).expect("a logged body");
    assert_eq!(read_back.sql(), body.sql(), "the log row's statements");
    assert_eq!(
        read_back.params(),
        body.params(),
        "the log row's parameters"
    );
    assert_eq!(read_back.digest(), body.digest(), "the log row's digest");

    // The same statements as an earlier release logged them, without the
    // clause, applied to one copy: the comparison the issue asked for.
    let fence = writer.fence();
    let old = Body::from_logged(&serde_json::json!({
        "statements": (0..8)
            .map(|i| format!("UPSERT item:{i} CONTENT $p{i};"))
            .collect::<Vec<_>>(),
        "params": (0..8)
            .map(|i| (format!("p{i}"), serde_json::json!({ "n": i, "text": text })))
            .collect::<serde_json::Map<String, serde_json::Value>>(),
    }))
    .expect("a logged body");
    let text_before = cluster.reply_text_bytes();
    let results_before = cluster.reply_results();
    let reply = apply(
        &cluster,
        A.0,
        A.1,
        NS,
        &database,
        &Entry {
            lsn: 2,
            prev: 1,
            prev_fence: fence,
            fence,
            tag: "old".into(),
            at: "2026-12-19T00:00:00Z".into(),
            body: old,
        },
    )
    .await
    .expect("the earlier release's body applies");
    assert!(matches!(reply.status, ApplyStatus::Ok), "{reply:?}");
    let echoed = cluster.reply_text_bytes() - text_before;
    let old_results = cluster.reply_results() - results_before;
    eprintln!(
        "M13: the same body without RETURN NONE, on one copy: {echoed} bytes of reply in {old_results} results"
    );
    assert!(
        echoed < 4096,
        "without the clause the guarded write's reply is as small: {echoed} bytes"
    );
    drop_set(&cluster, &database).await;
}

/// Two removals of different copies of one set, run at once under Postgres's
/// `READ COMMITTED`, never leave the set without a copy (scale-audit M21). The
/// count that guards `remove_copy_row`'s delete ran in the same statement as
/// the delete: two removals each saw 2 copies, each deleted its own row and
/// both committed, leaving none. Postgres only: the lease is claimed by hand,
/// and the copies exist nowhere but `repl_copy`.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn two_copy_removals_at_once_keep_the_last_copy() {
    let _guard = lock();
    surrealastic::migrate(&world().pg).await.expect("migrate");
    // At least two connections: one per removal at once.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect(&world().pg)
        .await
        .expect("pool");
    drop(tokio::join!(pool.acquire(), pool.acquire()));
    let holder = "m21";
    let lease = format!("writer:m21_{}", std::process::id());
    surrealastic::ensure_lease(&pool, &lease)
        .await
        .expect("ensure lease");
    let (fence, _) = surrealastic::claim_lease(&pool, &lease, holder, 120.0)
        .await
        .expect("claim lease")
        .expect("the lease is free");
    sqlx::query(
        "INSERT INTO repl_node (node_id, pool, url, zone, state)
         VALUES ($1, 'search', $2, 'z1', 'up'), ($3, 'search', $4, 'z2', 'up')
         ON CONFLICT (node_id) DO NOTHING",
    )
    .bind(A.0)
    .bind(A.1)
    .bind(B.0)
    .bind(B.1)
    .execute(&pool)
    .await
    .expect("nodes");
    let mut attempts = 0;
    let mut broken = None;
    for attempt in 1..=200 {
        let set_id = format!("m21_{}_{attempt}", std::process::id());
        sqlx::query(
            "INSERT INTO repl_set (set_id, pool, namespace, database, copies, ack, lease)
             VALUES ($1, 'search', $2, $3, 2, 1, $4)",
        )
        .bind(&set_id)
        .bind(NS)
        .bind(&set_id)
        .bind(&lease)
        .execute(&pool)
        .await
        .expect("set");
        sqlx::query(
            "INSERT INTO repl_copy (set_id, node_id, state)
             VALUES ($1, $2, 'in_sync'), ($1, $3, 'in_sync')",
        )
        .bind(&set_id)
        .bind(A.0)
        .bind(B.0)
        .execute(&pool)
        .await
        .expect("copies");
        let (first, second) = tokio::join!(
            surrealastic::remove_copy_row(&pool, &set_id, A.0, &lease, holder, fence),
            surrealastic::remove_copy_row(&pool, &set_id, B.0, &lease, holder, fence),
        );
        let first = first.expect("the removal on :28731");
        let second = second.expect("the removal on :28732");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM repl_copy WHERE set_id = $1")
            .bind(&set_id)
            .fetch_one(&pool)
            .await
            .expect("copies left");
        attempts = attempt;
        if left != 1 || first == second {
            broken = Some((attempt, first, second, left));
            break;
        }
    }
    sqlx::query("DELETE FROM repl_copy WHERE set_id LIKE 'm21\\_%'")
        .execute(&pool)
        .await
        .expect("copies gone");
    sqlx::query("DELETE FROM repl_set WHERE set_id LIKE 'm21\\_%'")
        .execute(&pool)
        .await
        .expect("sets gone");
    sqlx::query("DELETE FROM repl_lease WHERE name = $1")
        .bind(&lease)
        .execute(&pool)
        .await
        .expect("lease gone");
    eprintln!("M21: {attempts} pairs of removals at once on a 2-copy set");
    if let Some((attempt, first, second, left)) = broken {
        panic!(
            "attempt {attempt}: the removals returned {first} and {second}, {left} repl_copy rows left on the set"
        );
    }
}

/// The position sweep locks the copy rows it updates in `node_id` order, the
/// order `remove_copy_row` locks them in, before its UPDATE (scale-audit M21F).
/// The UPDATE alone locked them as its plan visited them: in the order of the
/// `unnest` list when it leads the join (the plan here, a function scan leading
/// a nested loop), in the physical order of `repl_copy` when that leads. A
/// removal holding the first row in `node_id` order and waiting for a second,
/// and a sweep holding the second and waiting for the first, is a lock cycle:
/// Postgres aborts one of them after `deadlock_timeout`. Postgres only: the
/// lease is claimed by hand, the copies exist nowhere but `repl_copy`. The
/// rows are inserted last to first in `node_id` order and the sweep's list is
/// reversed the same way: whichever side the plan leads with, the old
/// statement meets the rows last first.
///
/// A transaction by hand holds the first row, the one a removal locks first.
/// The sweep, on another connection, must wait there and hold no other row of
/// the set meanwhile: a `FOR UPDATE NOWAIT` on each from the holding
/// transaction must succeed.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn position_sweep_waits_on_the_first_copy_row_in_node_id_order() {
    const NODES: [&str; 3] = ["m21f-a", "m21f-b", "m21f-c"];
    const SWEEP: &str = "m21f-sweep";
    let _guard = lock();
    surrealastic::migrate(&world().pg).await.expect("migrate");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect(&world().pg)
        .await
        .expect("pool");
    // The sweep's pool: a bound on its wait and a name to find it by.
    let sweep_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query(
                    "SELECT set_config('lock_timeout', '10s', false),
                            set_config('application_name', $1, false)",
                )
                .bind(SWEEP)
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        })
        .connect(&world().pg)
        .await
        .expect("sweep pool");
    let holder = "m21f";
    let lease = format!("writer:m21f_{}", std::process::id());
    surrealastic::ensure_lease(&pool, &lease)
        .await
        .expect("ensure lease");
    let (fence, _) = surrealastic::claim_lease(&pool, &lease, holder, 120.0)
        .await
        .expect("claim lease")
        .expect("the lease is free");
    let set_id = format!("m21f_{}", std::process::id());
    for (at, node) in NODES.iter().enumerate() {
        sqlx::query(
            "INSERT INTO repl_node (node_id, pool, url, zone, state)
             VALUES ($1, 'search', $2, 'z1', 'up') ON CONFLICT (node_id) DO NOTHING",
        )
        .bind(node)
        .bind(format!("http://127.0.0.1:1/{at}"))
        .execute(&pool)
        .await
        .expect("node");
    }
    sqlx::query(
        "INSERT INTO repl_set (set_id, pool, namespace, database, copies, ack, lease)
         VALUES ($1, 'search', $2, $3, 3, 2, $4)",
    )
    .bind(&set_id)
    .bind(NS)
    .bind(&set_id)
    .bind(&lease)
    .execute(&pool)
    .await
    .expect("set");
    // Last to first in `node_id` order: the physical order is the reverse.
    sqlx::query(
        "INSERT INTO repl_copy (set_id, node_id, state)
         VALUES ($1, 'm21f-c', 'in_sync'), ($1, 'm21f-b', 'in_sync'), ($1, 'm21f-a', 'in_sync')",
    )
    .bind(&set_id)
    .execute(&pool)
    .await
    .expect("copies");
    // The plans, for the record: which order each statement's rows come in.
    let (first, mid, last) = (NODES[0], NODES[1], NODES[2]);
    let plans: [(&str, String); 4] = [
        (
            "the sweep's UPDATE",
            format!(
                "EXPLAIN (COSTS OFF) UPDATE repl_copy c SET applied_lsn = u.applied_lsn
                   FROM unnest(ARRAY['{last}', '{mid}', '{first}']::text[],
                               ARRAY[1, 2, 3]::bigint[]) AS u(node_id, applied_lsn)
                  WHERE c.set_id = '{set_id}' AND c.node_id = u.node_id
                    AND c.applied_lsn <> u.applied_lsn"
            ),
        ),
        (
            "the removal's SELECT",
            format!(
                "EXPLAIN (COSTS OFF) SELECT 1 FROM repl_copy
                  WHERE set_id = '{set_id}' ORDER BY node_id FOR UPDATE"
            ),
        ),
        (
            "park_set's UPDATE",
            format!(
                "EXPLAIN (COSTS OFF) UPDATE repl_copy SET reason = NULL
                  WHERE set_id = '{set_id}' AND reason = 'parked'"
            ),
        ),
        (
            "the sweep's pre-lock",
            format!(
                "EXPLAIN (COSTS OFF) SELECT 1 FROM repl_copy
                  WHERE set_id = '{set_id}'
                    AND node_id = ANY(ARRAY['{last}', '{mid}', '{first}']::text[])
                  ORDER BY node_id FOR UPDATE"
            ),
        ),
    ];
    for (what, sql) in &plans {
        let lines: Vec<String> = sqlx::query_scalar(sql)
            .fetch_all(&pool)
            .await
            .expect("explain");
        eprintln!("M21F: {what}:");
        for line in &lines {
            eprintln!("M21F:   {line}");
        }
    }
    // A removal's first row, held by hand.
    let mut held = pool.begin().await.expect("begin");
    sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM repl_copy WHERE set_id = $1 AND node_id = $2 FOR UPDATE",
    )
    .bind(&set_id)
    .bind(first)
    .fetch_one(&mut *held)
    .await
    .expect("hold the first row");
    // The sweep's list, reversed like the rows.
    let updates: Vec<(String, i64)> = [(last, 1), (mid, 2), (first, 3)]
        .iter()
        .map(|&(node, applied)| (node.to_string(), applied))
        .collect();
    let sweep = {
        let set_id = set_id.clone();
        let lease = lease.clone();
        let updates = updates.clone();
        tokio::spawn(async move {
            surrealastic::set_copy_positions(&sweep_pool, &set_id, &updates, &lease, holder, fence)
                .await
        })
    };
    // Wait until the sweep waits on the row.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_waiting = false;
    while Instant::now() < deadline {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE application_name = $1 AND wait_event_type = 'Lock'",
        )
        .bind(SWEEP)
        .fetch_one(&pool)
        .await
        .expect("waiting");
        if waiting > 0 {
            saw_waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Which other rows of the set the sweep holds while it waits. A NOWAIT
    // that fails aborts the transaction: each one sits in a savepoint.
    let mut took = Vec::new();
    for node in [mid, last] {
        sqlx::query("SAVEPOINT m21f")
            .execute(&mut *held)
            .await
            .expect("savepoint");
        let got = sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM repl_copy WHERE set_id = $1 AND node_id = $2 FOR UPDATE NOWAIT",
        )
        .bind(&set_id)
        .bind(node)
        .fetch_one(&mut *held)
        .await;
        match got {
            Ok(_) => {
                sqlx::query("RELEASE SAVEPOINT m21f")
                    .execute(&mut *held)
                    .await
                    .expect("release savepoint");
                eprintln!("M21F: while it waited on {first}, the sweep did not hold {node}");
            }
            Err(err) => {
                let locked = err
                    .as_database_error()
                    .is_some_and(|err| err.code().as_deref() == Some("55P03"));
                sqlx::query("ROLLBACK TO SAVEPOINT m21f")
                    .execute(&mut *held)
                    .await
                    .expect("rollback to savepoint");
                assert!(locked, "FOR UPDATE NOWAIT on {node}: {err}");
                eprintln!("M21F: while it waited on {first}, the sweep held {node}: {err}");
                took.push(node);
            }
        }
    }
    held.rollback().await.expect("release");
    let written = sweep.await.expect("sweep task").expect("the sweep");
    eprintln!(
        "M21F: the sweep waited: {saw_waiting}; it held {took:?} while it waited; it wrote {written} rows"
    );
    let stored: Vec<(String, i64)> = sqlx::query_as(
        "SELECT node_id, applied_lsn FROM repl_copy WHERE set_id = $1 ORDER BY node_id",
    )
    .bind(&set_id)
    .fetch_all(&pool)
    .await
    .expect("positions");
    sqlx::query("DELETE FROM repl_copy WHERE set_id = $1")
        .bind(&set_id)
        .execute(&pool)
        .await
        .expect("copies gone");
    sqlx::query("DELETE FROM repl_set WHERE set_id = $1")
        .bind(&set_id)
        .execute(&pool)
        .await
        .expect("set gone");
    sqlx::query("DELETE FROM repl_lease WHERE name = $1")
        .bind(&lease)
        .execute(&pool)
        .await
        .expect("lease gone");
    sqlx::query("DELETE FROM repl_node WHERE node_id = ANY($1)")
        .bind(Vec::from(NODES))
        .execute(&pool)
        .await
        .expect("nodes gone");
    assert!(
        saw_waiting,
        "the sweep did not wait on {first}, the row held before it"
    );
    assert!(
        took.is_empty(),
        "while it waited on {first} the sweep already held {took:?}: it locks the rows in the order its plan visits them"
    );
    assert_eq!(written, 3, "rows the sweep wrote");
    assert_eq!(
        stored,
        vec![
            (first.to_string(), 3),
            (mid.to_string(), 2),
            (last.to_string(), 1)
        ]
    );
}

/// A node that never answers: a loopback listener that accepts every
/// connection and holds it open without a byte, so the WebSocket handshake
/// never completes. On loopback because a node off loopback on a plaintext
/// url is refused before the dial (scale-audit L1); a closed port would reset
/// the connection at once instead of hanging (scale-audit L8).
struct Blackhole {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Blackhole {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("blackhole bind");
        let url = format!("http://{}", listener.local_addr().expect("blackhole addr"));
        listener
            .set_nonblocking(true)
            .expect("blackhole nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut held = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => held.push(stream),
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        Self {
            url,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Blackhole {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// scale-audit L8 (E11): node :28732's url is a black hole. `Cluster::conn`
/// to it returns within the dial bound (8 s, a send's bound; before: it did
/// not return at all), five senders at once cost one dial between them and
/// not one each (before: `dials()` grew by five), a catch-up on it ends
/// within that bound instead of hanging its lane (before: it never ended),
/// the four entries queued behind it cost no dial (the node's unanswered
/// dial is kept for a probe interval), and the fifth entry finds the queue at
/// `REPL_LAG_MAX` (4 here) and is not queued: the copy is `lagging`.
// The test-wide lock is held across awaits, as in every test here.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_black_holed_node_costs_one_dial_and_the_dial_bound_not_eight_seconds_per_entry() {
    let _guard = lock();
    let hole = Blackhole::start();
    let mut config = config();
    // The claim does not wait the default `down` for a copy that cannot answer.
    config.down = Duration::from_millis(300);
    // A failed dial is kept for one probe interval: a second here.
    config.probe = Duration::from_millis(1000);
    // Five entries behind a hung catch-up: the fifth overflows.
    config.lag_entries = 4;
    let kept_for = config.probe;
    let cluster = cluster_with(config).await;
    let set_id = format!("r{}", uuid_ish());
    let database = format!("recover_{}", uuid_ish());
    cluster
        .upsert_node(A.0, "search", A.1, "z1", 1, "up")
        .await
        .unwrap();
    cluster
        .upsert_node(B.0, "search", &hole.url, "z2", 1, "up")
        .await
        .unwrap();
    cluster
        .upsert_set(&SetRow {
            set_id: set_id.clone(),
            pool: "search".into(),
            namespace: NS.into(),
            database: database.clone(),
            copies: 2,
            ack: 1,
            lease: format!("writer:{set_id}"),
        })
        .await
        .unwrap();
    for (node, _) in [A, B] {
        cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
    }
    cluster.ensure(&set_id).await.unwrap();

    let mut failed: Vec<String> = Vec::new();
    macro_rules! check {
        ($ok:expr, $what:expr) => {{
            let ok = $ok;
            let what: String = $what;
            eprintln!("L8: {} {what}", if ok { "ok:" } else { "FAILED:" });
            if !ok {
                failed.push(what);
            }
        }};
    }
    let answered = |text: &str| text.contains("did not answer");
    let kept = |text: &str| text.contains("did not answer") && text.contains("kept");

    // E11: one dial returns within the dial bound (2 s), unanswered.
    let before = cluster.dials();
    let started = Instant::now();
    let bound = surrealastic::DIAL_TIMEOUT;
    let first =
        tokio::time::timeout(bound + Duration::from_secs(2), cluster.conn(B.0, &hole.url)).await;
    let first_elapsed = started.elapsed();
    check!(
        matches!(&first, Ok(Err(err)) if answered(&format!("{err:#}")) && !kept(&format!("{err:#}")))
            && first_elapsed >= bound
            && first_elapsed < bound + Duration::from_secs(2),
        format!(
            "E11: conn to the black hole: {} after {first_elapsed:?}, dials() grew by {}",
            match &first {
                Ok(Err(err)) => format!("Err({err:#})"),
                Ok(Ok(_)) => "Ok(a socket)".to_string(),
                Err(_) => format!("did not return within {:?}", bound + Duration::from_secs(2)),
            },
            cluster.dials() - before
        )
    );

    // Five senders at once: one dial between them at most, all answered within
    // the bound.
    let before = cluster.dials();
    let started = Instant::now();
    let mut senders = tokio::task::JoinSet::new();
    for _ in 0..5 {
        let cluster = cluster.clone();
        let url = hole.url.clone();
        senders.spawn(async move {
            cluster
                .conn(B.0, &url)
                .await
                .map(|_| ())
                .map_err(|err| format!("{err:#}"))
        });
    }
    let five = tokio::time::timeout(bound + Duration::from_secs(2), senders.join_all()).await;
    let five_elapsed = started.elapsed();
    let dials_for_five = cluster.dials() - before;
    check!(
        matches!(&five, Ok(all) if all.len() == 5
            && all.iter().all(|r| matches!(r, Err(text) if answered(text)))),
        format!(
            "five senders at once: {} after {five_elapsed:?}, dials() grew by {dials_for_five}",
            match &five {
                Ok(all) => format!(
                    "{} of 5 answered with an error ({} from a dial, {} kept), {} got a socket",
                    all.iter()
                        .filter(|r| matches!(r, Err(text) if answered(text)))
                        .count(),
                    all.iter()
                        .filter(|r| matches!(r, Err(text) if answered(text) && !kept(text)))
                        .count(),
                    all.iter()
                        .filter(|r| matches!(r, Err(text) if kept(text)))
                        .count(),
                    all.iter().filter(|r| r.is_ok()).count()
                ),
                Err(_) => format!("did not return within {:?}", bound + Duration::from_secs(2)),
            }
        )
    );
    check!(
        five_elapsed < Duration::from_secs(3) && dials_for_five <= 1,
        format!(
            "five senders at once cost {dials_for_five} dial(s) in {five_elapsed:?} (one at most)"
        )
    );

    // The kept failure stands for one probe interval; the catch-up below is
    // to dial for real, so it is waited out here.
    tokio::time::sleep(kept_for).await;

    // The writer: :28732 is unseen at the claim and, `down` past, left out.
    let writer = std::sync::Arc::new(cluster.claim(&set_id, "w").await.unwrap().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match writer.write(&set_id, doc(1), "t").await {
            Ok(lsn) => {
                assert_eq!(lsn, 1);
                break;
            }
            Err(err) if format!("{err:#}").contains("unseen") => {
                assert!(Instant::now() < deadline, "the copy stayed unseen: {err:#}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => panic!("write 1: {err:#}"),
        }
    }
    assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");

    // A catch-up on the black hole hangs in its dial; five writes are issued
    // meanwhile. :28731 acks each.
    let before = cluster.dials();
    let maint_before = cluster.maint_dials();
    // Timed from before the job is queued: the dial starts inside the job,
    // before the five writes below.
    let catch_up_started = Instant::now();
    let catch_up = tokio::spawn({
        let (writer, set_id) = (Arc::clone(&writer), set_id.clone());
        async move { writer.catch_up(&set_id).await }
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !writer.is_catching(&set_id, B.0).await || cluster.maint_dials() == maint_before {
        assert!(
            Instant::now() < deadline,
            "the catch-up did not reach its dial"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for n in 2..=6 {
        timeout_write(&writer, &set_id, n).await.expect("write");
    }
    let catching_after_writes = writer.is_catching(&set_id, B.0).await;
    let outcome = tokio::time::timeout(bound + Duration::from_secs(5), catch_up).await;
    let catch_up_elapsed = catch_up_started.elapsed();
    check!(
        matches!(&outcome, Ok(Ok(Err(_))))
            && catch_up_elapsed >= bound
            && catch_up_elapsed < bound + Duration::from_secs(3),
        format!(
            "catch-up on the black hole: {} after {catch_up_elapsed:?}",
            match &outcome {
                Ok(Ok(Err(err))) => format!("Err({err:#})"),
                Ok(Ok(Ok(()))) => "Ok".to_string(),
                Ok(Err(_)) => "the task panicked".to_string(),
                Err(_) => "did not end within 10 s".to_string(),
            }
        )
    );
    let catching_after = writer.is_catching(&set_id, B.0).await;
    check!(
        catching_after_writes && !catching_after,
        format!(
            "the copy was {} catching after the five writes and is {} after the catch-up",
            if catching_after_writes {
                "still"
            } else {
                "not"
            },
            if catching_after { "still" } else { "not" }
        )
    );
    check!(
        state(&cluster, &set_id, B.0).await == "lagging",
        format!(
            "the copy is {} after the catch-up",
            state(&cluster, &set_id, B.0).await
        )
    );
    let dials_for_queue = cluster.dials() - before;
    let maint_dials = cluster.maint_dials() - maint_before;
    check!(
        dials_for_queue == 0 && maint_dials == 1,
        format!(
            "the catch-up's dial and the four entries queued behind it: dials() grew by {dials_for_queue}, maint_dials() by {maint_dials}"
        )
    );
    // The queue behind the catch-up was capped: four entries reached the lane,
    // the fifth was never queued.
    let deadline = Instant::now() + Duration::from_secs(5);
    while cluster.sends_to(&set_id, B.0) < 4 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sends = cluster.sends_to(&set_id, B.0);
    check!(
        sends == 4,
        format!(
            "{sends} of the 5 entries issued behind the catch-up reached the copy's lane (REPL_LAG_MAX 4)"
        )
    );
    check!(
        state(&cluster, &set_id, A.0).await == "in_sync",
        format!(":28731 is {}", state(&cluster, &set_id, A.0).await)
    );
    assert_eq!(
        applied(&cluster, A, &database).await,
        6,
        ":28731 holds every entry"
    );
    drop_set(&cluster, &database).await;
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

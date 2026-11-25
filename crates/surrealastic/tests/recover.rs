//! recover.md step 1 (catch-up), on plain scratch sets. Profile `graph` search
//! nodes and a scratch Postgres.
//! `cargo test -p surrealastic --test recover --features fault`
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use surrealastic::{
    apply, log_ids, raw, remove_database, repl_state_row, ApplyStatus, Body, Cluster, Config, Entry,
    Fault, Health, SetRow, Writer, HOLE_TAG,
};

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

/// `compose up --wait` fails at once on a container another test binary just
/// unpaused and Docker still reports `unhealthy`. Retry until it clears.
fn search_up() {
    let args = [
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "300",
        "surreal-search-0",
        "surreal-search-1",
    ];
    for attempt in 1..=10 {
        let out = docker(&args);
        if out.status.success() {
            return;
        }
        assert!(
            attempt < 10,
            "docker {}\n{}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        std::thread::sleep(Duration::from_secs(2));
    }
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
struct Stopped(String);

impl Stopped {
    fn search_1() -> Self {
        Self::stop("surreal-search-1")
    }

    fn stop(service: &str) -> Self {
        let id = service_id(service);
        let out = docker(&["stop", "-t", "1", &id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Self(id)
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = docker(&["start", &self.0]);
    }
}

fn wait_port(port: u16) {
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
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!(":{port} did not become healthy");
}

fn config() -> Config {
    let mut config = Config::from_env();
    config.lease = Duration::from_secs(120);
    config.renew = Duration::from_secs(30);
    config.lag_entries = 100_000;
    config.lag = Duration::from_secs(600);
    // Occupied-lsn resends start at once, then 50 ms doubling to this cap.
    config.probe = Duration::from_millis(200);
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

async fn applied(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> i64 {
    let text = raw(
        cluster,
        node,
        url,
        NS,
        database,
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
    raw(
        cluster,
        node,
        url,
        NS,
        database,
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

/// The copies hold the same log, position, and rows, and :28732 is `in_sync`.
async fn same_copies(cluster: &Cluster, set_id: &str, database: &str, head: i64) {
    assert_eq!(applied(cluster, A, database).await, head, ":28731 position");
    assert_eq!(applied(cluster, B, database).await, head, ":28732 position");
    let want: Vec<i64> = (1..=head).collect();
    for (node, url) in [A, B] {
        let log = log_ids(cluster, node, url, NS, database, 1, head + 10)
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
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 1).await;
    {
        let _stopped = Stopped::search_1();
        cluster.disconnect(B.0).await;
        write_n(&writer, &set_id, 2, 1201).await;
    }
    wait_port(28732);
    writer.catch_up(&set_id).await.expect("catch-up");
    let reads = writer.catch_up_reads(&set_id).await;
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
    let text = raw(
        cluster,
        node,
        url,
        NS,
        database,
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
    let log_a = log_ids(cluster, A.0, A.1, NS, database, 1, head + 10)
        .await
        .unwrap();
    let log_b = log_ids(cluster, B.0, B.1, NS, database, 1, head + 10)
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
/// step 8, so the test deletes the range itself), and :28732 loses the set's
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
    assert_eq!(cluster.snapshots(), 1, "stale source_applied skipped snapshot");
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
// recover.md step 3: occupied lsn and refused copies.
// ---------------------------------------------------------------------------

async fn log_of(cluster: &Cluster, (node, url): (&str, &str), database: &str) -> Vec<i64> {
    log_ids(cluster, node, url, NS, database, 1, 1000)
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

/// Refused copy: `ack` 2, :28732 rejects every body. :28731 commits entry 4 and
/// keeps it: its position never goes back. :28732 is `refused`; over 3 s at a
/// 200 ms probe, and on an explicit catch-up, it is sent nothing. The call has
/// not returned, a second write gets no new lsn, and the set is red. Repair is
/// recover.md step 6.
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
    let deadline = Instant::now() + Duration::from_secs(10);
    while state(&cluster, &set_id, B.0).await != "refused" {
        assert!(Instant::now() < deadline, ":28732 never became refused");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        applied(&cluster, A, &database).await,
        4,
        ":28731 kept entry 4"
    );
    let sent = cluster.sends_to(&set_id, B.0);
    let watch_until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < watch_until {
        assert_eq!(applied(&cluster, A, &database).await, 4, ":28731 went back");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = writer.catch_up(&set_id).await;
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "a refused copy was sent a resend or a catch-up"
    );
    assert!(!first.is_finished(), "the call returned without ack 2");
    let second = {
        let (writer, set_id) = (writer.clone(), set_id.clone());
        tokio::spawn(async move { writer.write(&set_id, doc(5), "t").await })
    };
    still_waiting(&second, Duration::from_millis(500)).await;
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4]);
    assert_eq!(state(&cluster, &set_id, B.0).await, "refused");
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

/// Nobody committed, every miss transport: the entry never became history.
/// The head rolls back and the caller gets the error; the lsn is not occupied.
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
/// lands, the head is past every copy, and without a rederive every later
/// write would get `gap` and fail. After the fault is cleared the set takes
/// the next write at the copies' real head, and both logs stay contiguous.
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

async fn timeout_write(writer: &Writer, set_id: &str, n: i64) -> anyhow::Result<i64> {
    tokio::time::timeout(Duration::from_secs(10), writer.write(set_id, doc(n), "t"))
        .await
        .expect("the write must not hang")
}

/// `ack` 1, as on a search shard: :28731 acks, so the call returns. :28732's
/// rejection arrives after: it is `refused`, not `lagging`, and later entries
/// are not sent to it.
#[tokio::test]
async fn late_refusal_after_ack() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    write_n(&writer, &set_id, 1, 2).await;
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodyAlways));
    assert_eq!(timeout_write(&writer, &set_id, 3).await.unwrap(), 3);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state(&cluster, &set_id, B.0).await != "refused" {
        assert!(Instant::now() < deadline, ":28732 never became refused");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let sent = cluster.sends_to(&set_id, B.0);
    write_n(&writer, &set_id, 4, 6).await;
    assert_eq!(
        cluster.sends_to(&set_id, B.0),
        sent,
        "entries went to a refused copy"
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
    cluster.set_fault(&set_id, B.0, Some(Fault::RejectBodySlowOnce));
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
    tokio::time::timeout(Duration::from_secs(15), catching)
        .await
        .expect("catch-up must finish")
        .unwrap()
        .expect("catch-up replay");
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
        assert_eq!(state(&cluster, &set_id, B.0).await, "lagging");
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
    let text = raw(
        cluster,
        node,
        url,
        NS,
        database,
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
    assert_eq!(applied(&cluster, B, &database).await, 4, ":28732 was not filled");
    assert_eq!(next.write(&set_id, doc(5), "t").await.unwrap(), 5);
    drop_set(&cluster, &database).await;
}

/// The writer stops after :28731 commits entry 4 and before :28732 does. The
/// next claim fences both copies without moving `applied_lsn`, takes :28731 as
/// the reference, and fills :28732 with that old-fence entry.
#[tokio::test]
async fn takeover() {
    let _guard = lock();
    let cluster = cluster().await;
    let (set_id, database) = plain_set(&cluster, 1).await;
    let writer = cluster.claim(&set_id, "w").await.unwrap().unwrap();
    let old_fence = writer.fence();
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
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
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
    assert_eq!(applied(&cluster, B, &database).await, 4, ":28732 was not filled");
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
    cluster
        .upsert_copy(&set_id, B.0, "lagging")
        .await
        .unwrap();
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

/// Same lsn, different fence: :28732 holds a divergent tip. The claim must
/// not promote it or use it as a catch-up source — it is `failed` until
/// repair (N3). The next write goes only to the copy with the valid tip.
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
    // Rewrite history at the tip of :28732: same lsn 4, a lower fence.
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
    let next = cluster.claim(&set_id, "w2").await.unwrap().unwrap();
    assert_eq!(
        state(&cluster, &set_id, B.0).await,
        "failed",
        "a divergent tip was not quarantined"
    );
    assert_eq!(
        state(&cluster, &set_id, A.0).await,
        "in_sync",
        ":28731 holds the valid tip"
    );
    assert_eq!(next.write(&set_id, doc(5), "t").await.unwrap(), 5);
    assert_eq!(log_of(&cluster, A, &database).await, vec![1, 2, 3, 4, 5]);
    assert_eq!(
        log_of(&cluster, B, &database).await,
        vec![1, 2, 3, 4],
        ":28732 received an entry while quarantined"
    );
    drop_set(&cluster, &database).await;
}

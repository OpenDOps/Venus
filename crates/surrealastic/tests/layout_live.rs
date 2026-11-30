//! Step 5 live checks. Profile `graph` and a scratch Postgres.
//! `cargo test -p surrealastic --test layout_live --features fault`
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use surrealastic::{
    log_ids, raw, remove_database, shard_set_id, Body, BoxFut, Cluster, Config, Fault, Health,
    Item, Layout, LayoutRow, Owner, SetRow,
};
use tokio::task::JoinHandle;

const NS: &str = "layout";

struct World {
    pg: String,
}

unsafe extern "C" {
    fn atexit(cb: extern "C" fn()) -> i32;
}

static PG_NAME: Mutex<String> = Mutex::new(String::new());
static GRAPH: OnceLock<String> = OnceLock::new();

extern "C" fn remove_pg() {
    let Ok(name) = PG_NAME.lock() else { return };
    if name.is_empty() {
        return;
    }
    let _ = Command::new("docker")
        .args(["rm", "-f", name.as_str()])
        .output();
    let graph = format!("surrealastic-graph-{}", std::process::id());
    let _ = Command::new("docker")
        .args(["rm", "-f", graph.as_str()])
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

fn compose(args: &[&str]) -> String {
    let mut full = vec!["compose"];
    full.extend_from_slice(args);
    let out = docker(&full);
    assert!(
        out.status.success(),
        "docker {}\n{}\n{}",
        full.join(" "),
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn surreal_on(port: u16) -> bool {
    let out = Command::new("curl")
        .args([
            "-sI",
            "--max-time",
            "2",
            &format!("http://127.0.0.1:{port}/health"),
        ])
        .output();
    let Ok(out) = out else { return false };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    text.contains("200") && !text.contains("nginx")
}

/// Compose publishes the graph on :28730. When that port is already taken, the
/// commit set runs in a scratch SurrealDB container on a free port.
fn ensure_graph() -> String {
    let up = docker(&[
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "120",
        "surreal-graph",
    ]);
    if up.status.success() && surreal_on(28730) {
        return "http://127.0.0.1:28730".to_string();
    }
    let name = format!("surrealastic-graph-{}", std::process::id());
    let _ = docker(&["rm", "-f", &name]);
    let started = docker(&[
        "run",
        "-d",
        "--name",
        &name,
        "-p",
        "127.0.0.1::8000",
        "-e",
        "SURREAL_USER=venus",
        "-e",
        "SURREAL_PASS=venus",
        "surrealdb/surrealdb:v2.7.0",
        "start",
        "rocksdb:/tmp/graph.db",
    ]);
    assert!(
        started.status.success(),
        "graph container: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let mapped = docker(&["port", &name, "8000"]);
    let host_port = String::from_utf8_lossy(&mapped.stdout)
        .trim()
        .rsplit(':')
        .next()
        .unwrap()
        .parse::<u16>()
        .unwrap();
    wait_port(host_port);
    format!("http://127.0.0.1:{host_port}")
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        let listed = docker(&["ps", "-aq", "--filter", "name=surrealastic-"]);
        for id in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
            let _ = docker(&["rm", "-f", id]);
        }
        compose(&[
            "--profile",
            "graph",
            "up",
            "-d",
            "--wait",
            "--wait-timeout",
            "300",
            "surreal-search-0",
            "surreal-search-1",
        ]);
        for port in [28731_u16, 28732] {
            wait_port(port);
        }
        let graph = ensure_graph();
        let _ = GRAPH.set(graph);
        let name = format!("surrealastic-pg-{}", std::process::id());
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

fn service_id(service: &str) -> String {
    let out = compose(&["ps", "-q", service]);
    out.lines().next().unwrap_or("").trim().to_string()
}

struct Paused(Vec<String>);
impl Drop for Paused {
    fn drop(&mut self) {
        for id in &self.0 {
            let _ = docker(&["unpause", id]);
        }
    }
}

fn pause(services: &[&str]) -> Paused {
    let ids: Vec<String> = services.iter().map(|service| service_id(service)).collect();
    for id in &ids {
        let out = docker(&["pause", id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Paused(ids)
}

/// `docker kill` for the life of the value, `docker start` on drop or on ask.
struct Killed(String);

impl Killed {
    fn search_1() -> Self {
        let id = service_id("surreal-search-1");
        let out = docker(&["kill", &id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Self(id)
    }

    fn start(&self) {
        let out = docker(&["start", &self.0]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = docker(&["start", &self.0]);
    }
}

fn wait_port(port: u16) {
    for _ in 0..60 {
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
    config.retain_log = false;
    config
}

async fn cluster() -> Cluster {
    Cluster::connect(&world().pg, config())
        .await
        .expect("cluster")
}

async fn gate() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}

fn stamp() -> String {
    static N: AtomicUsize = AtomicUsize::new(1);
    format!(
        "{}{:x}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

struct Hooks {
    rebuilds: AtomicUsize,
    lost: AtomicUsize,
    schema: Vec<String>,
    schema_calls: AtomicUsize,
}

impl Owner for Hooks {
    fn schema<'a>(&'a self, _set: &'a str) -> BoxFut<'a, anyhow::Result<Vec<String>>> {
        self.schema_calls.fetch_add(1, Ordering::SeqCst);
        let schema = self.schema.clone();
        Box::pin(async move { Ok(schema) })
    }
    fn rebuild<'a>(&'a self, _set: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        self.rebuilds.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn lost<'a>(&'a self, _set: &'a str, _tags: &'a [String]) -> BoxFut<'a, anyhow::Result<()>> {
        self.lost.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

struct Scratch {
    db_id: String,
    commit_db: String,
    shards: Vec<ShardDb>,
}

struct ShardDb {
    set_id: String,
    database: String,
    nodes: Vec<&'static str>,
}

fn node_url(node: &str) -> &'static str {
    match node {
        "g8000" => GRAPH.get().expect("graph endpoint").as_str(),
        "n28731" => "http://127.0.0.1:28731",
        "n28732" => "http://127.0.0.1:28732",
        other => panic!("unknown node {other}"),
    }
}

async fn scratch(
    cluster: &Cluster,
    homes: &[Vec<&'static str>],
    next: Option<i32>,
    owner: Option<Arc<dyn Owner>>,
) -> (Layout, Scratch) {
    for (node, url, pool, zone) in [
        ("g8000", node_url("g8000"), "graph", "z0"),
        ("n28731", "http://127.0.0.1:28731", "search", "z1"),
        ("n28732", "http://127.0.0.1:28732", "search", "z2"),
    ] {
        cluster
            .upsert_node(node, pool, url, zone, 1, "up")
            .await
            .unwrap();
    }
    let id = stamp();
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
        .upsert_copy(&commit_set, "g8000", "in_sync")
        .await
        .unwrap();
    let mut shards = Vec::new();
    let span = homes.len() as i32;
    let shard_count = if next.is_some() { 2 } else { span };
    for shard in 0..span {
        let set_id = shard_set_id(&db_id, 1, shard);
        let database = format!("s{id}{shard}");
        let nodes = homes[shard as usize].clone();
        cluster
            .upsert_set(&SetRow {
                set_id: set_id.clone(),
                pool: "search".into(),
                namespace: NS.into(),
                database: database.clone(),
                copies: nodes.len() as i32,
                ack: 1,
                lease: lease.clone(),
            })
            .await
            .unwrap();
        for node in &nodes {
            cluster.upsert_copy(&set_id, node, "in_sync").await.unwrap();
        }
        shards.push(ShardDb {
            set_id,
            database,
            nodes,
        });
    }
    cluster
        .upsert_layout(&LayoutRow {
            db_id: db_id.clone(),
            commit_set,
            epoch: 1,
            shard_count,
            shard_count_next: next,
            replica_count: 1,
            shard_ack: 1,
        })
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &db_id, "holder", owner)
        .await
        .expect("layout");
    (
        layout,
        Scratch {
            db_id,
            commit_db,
            shards,
        },
    )
}

async fn finish(cluster: &Cluster, scratch: &Scratch) {
    let _ = remove_database(cluster, "g8000", node_url("g8000"), NS, &scratch.commit_db).await;
    for shard in &scratch.shards {
        for node in &shard.nodes {
            let _ = remove_database(cluster, node, node_url(node), NS, &shard.database).await;
        }
    }
}

fn row_item(key: i64, name: &str) -> Item {
    Item {
        key,
        item: name.into(),
        tag: "job".into(),
        rids: vec![format!("row:{key}")],
        body: Body::new().upsert(&format!("row:{key}"), serde_json::json!({ "n": key })),
        delete: false,
    }
}

fn heading_item(text: &str) -> Item {
    Item {
        key: 0,
        item: "heading".into(),
        tag: "job".into(),
        rids: vec!["heading:doc1".into()],
        body: Body::new().upsert(
            "heading:doc1",
            serde_json::json!({ "text": text, "body": text }),
        ),
        delete: false,
    }
}

async fn q(cluster: &Cluster, node: &str, database: &str, sql: &str) -> String {
    raw(cluster, node, node_url(node), NS, database, sql)
        .await
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
}

async fn logs(cluster: &Cluster, node: &str, database: &str) -> Vec<i64> {
    log_ids(cluster, node, node_url(node), NS, database, 1, 500)
        .await
        .unwrap()
}

fn commit_is_number(commit: i64) {
    assert!(commit > 0, "{commit}");
    assert!(
        !commit.to_string().contains("shard"),
        "write result names a shard: {commit}"
    );
}

async fn until<F, Fut>(label: &str, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if probe().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("timed out waiting for {label}");
}

async fn still_waiting<T>(task: &JoinHandle<T>, wait: Duration) {
    tokio::time::sleep(wait).await;
    assert!(
        !task.is_finished(),
        "task returned while another shard still held apply"
    );
}

#[tokio::test]
async fn commit_returns_and_queued_apply() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["g8000"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let paused = pause(&["surreal-search-0", "surreal-search-1"]);
    let commit = layout
        .write(Body::new(), vec![row_item(0, "a"), row_item(1, "b")])
        .await
        .expect("commit acks");
    commit_is_number(commit);
    let on_commit = q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        "SELECT * FROM _layout_item;",
    )
    .await;
    assert!(
        on_commit.contains("a") && on_commit.contains("b"),
        "{on_commit}"
    );
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await.len(), 1);
    let shard0 = q(
        &cluster,
        "g8000",
        &scratch.shards[0].database,
        "SELECT * FROM row;",
    )
    .await;
    assert!(shard0.contains("row:0") || shard0.contains('0'), "{shard0}");
    let lag = layout.lag().await.unwrap();
    assert_eq!(lag.iter().find(|row| row.shard == 0).unwrap().behind, 0);
    assert!(
        lag.iter().find(|row| row.shard == 1).unwrap().behind > 0,
        "{lag:?}"
    );
    drop(paused);
    wait_port(28731);
    wait_port(28732);
    until("queued item on shard 1", || {
        let cluster = cluster.clone();
        let database = scratch.shards[1].database.clone();
        async move {
            for node in ["n28731", "n28732"] {
                let text = raw(
                    &cluster,
                    node,
                    node_url(node),
                    NS,
                    &database,
                    "SELECT * FROM row;",
                )
                .await
                .unwrap_or_default();
                if text.contains("row:1") || text.contains("n: 1") || text.contains("\"n\":1") {
                    return true;
                }
            }
            false
        }
    })
    .await;
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await.len(), 1);
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn queue_order() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["g8000"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let paused = pause(&["surreal-search-0", "surreal-search-1"]);
    let mut third = 0;
    for n in 1..=3 {
        let mut item = row_item(1, "seq");
        item.body = Body::new().upsert("row:1", serde_json::json!({ "n": n }));
        item.rids = vec!["row:1".into()];
        third = layout.write(Body::new(), vec![item]).await.expect("commit");
        commit_is_number(third);
    }
    drop(paused);
    wait_port(28731);
    wait_port(28732);
    let database = scratch.shards[1].database.clone();
    until("three commits on shard 1", || {
        let cluster = cluster.clone();
        let database = database.clone();
        async move { logs(&cluster, "n28731", &database).await.len() >= 3 }
    })
    .await;
    let text = q(
        &cluster,
        "n28731",
        &scratch.shards[1].database,
        "SELECT * FROM row:1;",
    )
    .await;
    assert!(text.contains('3'), "{text}");
    let cursor = q(
        &cluster,
        "n28731",
        &scratch.shards[1].database,
        "SELECT * FROM _layout:cursor;",
    )
    .await;
    assert!(
        cursor.contains(&third.to_string()),
        "{cursor} third {third}"
    );
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await.len(), 3);
    finish(&cluster, &scratch).await;
}

/// A shard copy comes back while commit A is still queued for it. The next
/// write (commit B) must not reach the shard before A: the cursor ends at B and
/// the row holds B's body. The pump is held so the revive window stays open.
#[tokio::test]
async fn queue_order_under_revive() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let versioned = |n: i64| {
        let mut item = row_item(1, "rev");
        item.body = Body::new().upsert("row:1", serde_json::json!({ "n": n }));
        item
    };
    layout.hold_pump(true);
    let first = {
        let _paused = pause(&["surreal-search-0", "surreal-search-1"]);
        layout
            .write(Body::new(), vec![versioned(100)])
            .await
            .expect("commit A")
    };
    wait_port(28731);
    wait_port(28732);
    assert_eq!(layout.queued(1).await, vec![first], "A is queued");
    let revived = &scratch.shards[1].set_id;
    until("shard 1 copies in_sync again", || {
        let layout = &layout;
        let cluster = &cluster;
        async move {
            let _ = layout.catch_up(revived).await;
            cluster
                .copies(revived)
                .await
                .map(|copies| copies.iter().all(|copy| copy.state == "in_sync"))
                .unwrap_or(false)
        }
    })
    .await;
    assert_eq!(
        layout.queued(1).await,
        vec![first],
        "A still queued after revive"
    );

    let second = layout
        .write(Body::new(), vec![versioned(200)])
        .await
        .expect("commit B");
    assert!(second > first);
    layout.hold_pump(false);
    until("queue drained", || {
        let layout = &layout;
        async move { layout.queued(0).await.is_empty() && layout.queued(1).await.is_empty() }
    })
    .await;
    let database = &scratch.shards[1].database;
    for node in ["n28731", "n28732"] {
        let row = q(&cluster, node, database, "SELECT n FROM row:1;").await;
        assert!(row.contains("200"), "{node} kept the older body: {row}");
        let cursor = q(
            &cluster,
            node,
            database,
            "SELECT commit FROM _layout:cursor;",
        )
        .await;
        assert!(
            cursor.contains(&second.to_string()),
            "{node} cursor went back: {cursor} (A {first}, B {second})"
        );
    }
    let lag = layout.lag().await.unwrap();
    assert!(lag.iter().all(|row| row.behind == 0), "{lag:?}");
    finish(&cluster, &scratch).await;
}

/// A write waiting on shard 1 must not hold shard 0's apply lock. The pump
/// drains shard 0, and a later write applies there, while shard 1 is still
/// blocked.
#[tokio::test]
async fn waiting_shard_does_not_block_other_shards() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731"], vec!["n28732"]], None, None).await;
    assert!(
        layout.apply_lock_blocks(0, 0).await,
        "one shard still serializes"
    );
    assert!(
        !layout.apply_lock_blocks(0, 1).await,
        "shard apply locks are shared"
    );
    assert!(
        !layout.apply_lock_blocks(1, 0).await,
        "shard apply locks are shared"
    );

    let versioned = |n: i64| {
        let mut item = row_item(0, "m5");
        item.body = Body::new().upsert("row:0", serde_json::json!({ "n": n }));
        item
    };
    let layout = Arc::new(layout);
    layout.hold_pump(true);
    let first = {
        let _paused = pause(&["surreal-search-0", "surreal-search-1"]);
        layout
            .write(Body::new(), vec![versioned(100)])
            .await
            .expect("commit A")
    };
    wait_port(28731);
    wait_port(28732);
    for shard in [&scratch.shards[0].set_id, &scratch.shards[1].set_id] {
        until("copy in_sync again", || {
            let layout = &layout;
            let cluster = &cluster;
            let shard = shard.clone();
            async move {
                let _ = layout.catch_up(&shard).await;
                cluster
                    .copies(&shard)
                    .await
                    .map(|copies| copies.iter().all(|copy| copy.state == "in_sync"))
                    .unwrap_or(false)
            }
        })
        .await;
    }
    assert_eq!(layout.queued(0).await, vec![first], "A queued on shard 0");
    assert_eq!(layout.queued(1).await, vec![first], "A queued on shard 1");

    let held = layout.lock_apply(1).await;
    layout.hold_pump(false);
    until("pump drained shard 0", || {
        let layout = &layout;
        async move { layout.queued(0).await.is_empty() }
    })
    .await;
    assert_eq!(
        layout.queued(1).await,
        vec![first],
        "shard 1 apply lock is not per-shard; pump drained it too"
    );
    let database0 = scratch.shards[0].database.clone();
    let row = q(&cluster, "n28731", &database0, "SELECT n FROM row:0;").await;
    assert!(row.contains("100"), "shard 0 missed A: {row}");

    let layout_b = Arc::clone(&layout);
    let write_b =
        tokio::spawn(async move { layout_b.write(Body::new(), vec![versioned(200)]).await });
    until("shard 0 applied B", || {
        let cluster = &cluster;
        let database0 = database0.clone();
        async move {
            q(cluster, "n28731", &database0, "SELECT n FROM row:0;")
                .await
                .contains("200")
        }
    })
    .await;
    still_waiting(&write_b, Duration::from_millis(400)).await;
    assert_eq!(
        layout.queued(1).await,
        vec![first],
        "B applied on shard 1 while that lock was held"
    );

    drop(held);
    until("shard 1 drained", || {
        let layout = &layout;
        async move { layout.queued(1).await.is_empty() }
    })
    .await;
    write_b.await.expect("join B").expect("write B");
    let row = q(
        &cluster,
        "n28732",
        &scratch.shards[1].database,
        "SELECT commit FROM _layout:cursor;",
    )
    .await;
    assert!(!row.is_empty(), "shard 1 cursor {row}");
    finish(&cluster, &scratch).await;
}

/// Each probe tick TCP-probes a node once, even when the node hosts several
/// sets, and probes every node concurrently so one dead node costs one 400 ms
/// timeout, not one per set.
#[tokio::test]
async fn probe_each_node_once_per_tick() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(0, "a"), row_item(1, "b")])
        .await
        .expect("warm-up");
    let paused = pause(&["surreal-search-1"]);
    let before = layout.tcp_probes().await;
    let started = Instant::now();
    layout.probe_now().await;
    let elapsed = started.elapsed();
    drop(paused);
    wait_port(28732);
    let after = layout.tcp_probes().await;
    let delta =
        |node: &str| after.get(node).copied().unwrap_or(0) - before.get(node).copied().unwrap_or(0);
    assert_eq!(delta("n28732"), 1, "dead node probed per set: {after:?}");
    assert_eq!(delta("n28731"), 1, "live node probed per set: {after:?}");
    assert_eq!(
        delta("g8000"),
        1,
        "commit node probed extra times: {after:?}"
    );
    assert!(
        elapsed < Duration::from_millis(900),
        "serial node probes: {elapsed:?}"
    );
    finish(&cluster, &scratch).await;
}

/// The probe queues catch-up and returns; it does not wait the 8 s catch-up
/// timeout before looking at the next set.
#[tokio::test]
async fn probe_does_not_wait_for_catch_up() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .expect("warm-up");
    {
        let _paused = pause(&["surreal-search-1"]);
        layout
            .write(Body::new(), vec![row_item(2, "b")])
            .await
            .expect("lag :28732");
    }
    wait_port(28732);
    let set = scratch.shards[0].set_id.clone();
    let started = Instant::now();
    layout.probe_now().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "probe awaited catch-up: {elapsed:?}"
    );
    until("catch-up finished", || {
        let layout = &layout;
        let set = set.clone();
        async move { !layout.is_catching(&set, "n28732").await }
    })
    .await;
    finish(&cluster, &scratch).await;
}

/// A catch-up that fails while the node still answers records backoff in
/// `finish`. The next probe tick skips that copy.
#[tokio::test]
async fn catch_up_failure_backs_off() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .expect("warm-up");
    let set = scratch.shards[0].set_id.clone();
    cluster.set_fault(&set, "n28732", Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![row_item(2, "b")])
        .await
        .expect("lag :28732");
    until("n28732 lagging", || {
        let cluster = &cluster;
        let set = set.clone();
        async move {
            cluster
                .copies(&set)
                .await
                .map(|copies| {
                    copies
                        .iter()
                        .any(|copy| copy.node_id == "n28732" && copy.state == "lagging")
                })
                .unwrap_or(false)
        }
    })
    .await;
    layout.probe_now().await;
    until("catch-up failed", || {
        let layout = &layout;
        let set = set.clone();
        async move { !layout.is_catching(&set, "n28732").await }
    })
    .await;
    assert!(
        layout.in_backoff(&set, "n28732").await,
        "finish did not record backoff"
    );
    let sent = cluster.sends_to(&set, "n28732");
    layout.probe_now().await;
    assert!(
        !layout.is_catching(&set, "n28732").await,
        "probe retried a copy in backoff"
    );
    assert_eq!(
        cluster.sends_to(&set, "n28732"),
        sent,
        "backoff still sent to :28732"
    );
    cluster.set_fault(&set, "n28732", None);
    layout.catch_up(&set).await.expect("explicit catch-up");
    assert!(
        !layout.in_backoff(&set, "n28732").await,
        "success did not clear backoff"
    );
    finish(&cluster, &scratch).await;
}

/// Shard, `ack` 1. :28732 holds one entry :28731 does not, and Postgres calls
/// :28732 `lagging` while :28731 is `in_sync`. The claim's head is :28732's
/// tip, :28731 receives that entry, and the next write is sent to :28732 (H3, H4).
#[tokio::test]
async fn lagging_ahead_shard_is_the_reference() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .expect("both copies");
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    until("both copies hold the first entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let a = logs(&cluster, "n28731", &database).await;
            !a.is_empty() && a == logs(&cluster, "n28732", &database).await
        }
    })
    .await;
    let behind = logs(&cluster, "n28731", &database).await;
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![row_item(1, "b")])
        .await
        .expect("ack on :28732");
    until(":28732 is ahead and :28731 is lagging", || {
        let cluster = &cluster;
        let set = set.clone();
        let database = database.clone();
        let behind = behind.clone();
        async move {
            let a = logs(&cluster, "n28731", &database).await;
            let b = logs(&cluster, "n28732", &database).await;
            let lagging = cluster.copies(&set).await.map(|copies| {
                copies
                    .iter()
                    .any(|copy| copy.node_id == "n28731" && copy.state == "lagging")
            });
            lagging.unwrap_or(false) && a == behind && b.len() > behind.len()
        }
    })
    .await;
    let ahead = logs(&cluster, "n28732", &database).await;
    cluster.set_fault(&set, "n28731", None);
    cluster
        .upsert_copy(&set, "n28732", "lagging")
        .await
        .unwrap();
    cluster
        .upsert_copy(&set, "n28731", "in_sync")
        .await
        .unwrap();
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("claim");
    assert_eq!(
        logs(&cluster, "n28731", &database).await,
        ahead,
        ":28731 did not receive :28732's tip"
    );
    assert_eq!(logs(&cluster, "n28732", &database).await, ahead);
    let copies = cluster.copies(&set).await.unwrap();
    let ahead_copy = copies.iter().find(|copy| copy.node_id == "n28732").unwrap();
    assert_eq!(
        ahead_copy.state, "in_sync",
        ":28732 was left lagging after it was the reference"
    );
    layout
        .write(Body::new(), vec![row_item(2, "c")])
        .await
        .expect("next write");
    until("the next write reaches :28732", || {
        let cluster = &cluster;
        let database = database.clone();
        let ahead = ahead.clone();
        async move { logs(&cluster, "n28732", &database).await.len() > ahead.len() }
    })
    .await;
    finish(&cluster, &scratch).await;
}

/// A shorter shard log is a prefix only when every lsn it holds has the same
/// fence on the reference. A matching leading slice is filled. A tip that
/// matches while an earlier lsn does not is left `failed`, and the reference
/// tail is not replayed onto it (M1).
#[tokio::test]
async fn a_shard_prefix_is_the_whole_shorter_log() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    for (key, name) in [(0_i64, "a"), (1, "b"), (2, "c")] {
        layout
            .write(Body::new(), vec![row_item(key, name)])
            .await
            .unwrap_or_else(|err| panic!("{name}: {err}"));
    }
    until("both copies hold three entries", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let ahead = logs(&cluster, "n28731", &database).await;
            ahead == vec![1, 2, 3] && ahead == logs(&cluster, "n28732", &database).await
        }
    })
    .await;
    cluster.set_fault(&set, "n28732", Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![row_item(3, "d")])
        .await
        .expect("ack on :28731");
    until(":28731 holds the fourth entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move { logs(&cluster, "n28731", &database).await == vec![1, 2, 3, 4] }
    })
    .await;
    assert_eq!(logs(&cluster, "n28732", &database).await, vec![1, 2, 3]);
    cluster.set_fault(&set, "n28732", None);
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "prefix", None)
        .await
        .expect("a real prefix fills");
    assert_eq!(
        logs(&cluster, "n28732", &database).await,
        vec![1, 2, 3, 4],
        "a real prefix was not filled"
    );
    let tip_fence = fence_at(&cluster, "n28732", &database, 3).await;
    q(
        &cluster,
        "n28732",
        &database,
        "DELETE _repl_log:4; UPDATE _repl_log:2 SET fence = 9;",
    )
    .await;
    q(
        &cluster,
        "n28732",
        &database,
        &format!("UPDATE _repl:state SET applied_lsn = 3, applied_fence = {tip_fence};"),
    )
    .await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "diverge", None)
        .await
        .expect("claim");
    assert_eq!(
        logs(&cluster, "n28732", &database).await,
        vec![1, 2, 3],
        "the reference tail was sent onto a log that differs at lsn 2"
    );
    assert_eq!(fence_at(&cluster, "n28732", &database, 2).await, 9);
    assert_eq!(logs(&cluster, "n28731", &database).await, vec![1, 2, 3, 4]);
    let copies = cluster.copies(&set).await.unwrap();
    let behind = copies.iter().find(|copy| copy.node_id == "n28732").unwrap();
    assert_eq!(
        behind.state, "failed",
        "a divergent shorter log stayed writable"
    );
    layout
        .write(Body::new(), vec![row_item(4, "e")])
        .await
        .expect("next write");
    until("the next write reaches :28731", || {
        let cluster = &cluster;
        let database = database.clone();
        async move { logs(&cluster, "n28731", &database).await.len() == 5 }
    })
    .await;
    assert_eq!(
        logs(&cluster, "n28732", &database).await,
        vec![1, 2, 3],
        "a failed copy received the next entry"
    );
    finish(&cluster, &scratch).await;
}

/// :28732 holds the tip and then misses the claim. The next commit acks, and
/// that shard does not reuse the tip's lsn. When :28732 answers, it is the
/// reference, :28731 replays the tip, and the queued commit is the next lsn
/// on both (H5). A paused container hangs the state read (M3), so the miss is
/// a held state fault.
#[tokio::test]
async fn a_silent_shard_copy_keeps_its_lsn() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .expect("both copies");
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    until("both copies hold the first entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let a = logs(&cluster, "n28731", &database).await;
            !a.is_empty() && a == logs(&cluster, "n28732", &database).await
        }
    })
    .await;
    let behind = logs(&cluster, "n28731", &database).await;
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![row_item(1, "b")])
        .await
        .expect("ack on :28732");
    until(":28732 is ahead", || {
        let cluster = &cluster;
        let database = database.clone();
        let behind = behind.clone();
        async move {
            let a = logs(&cluster, "n28731", &database).await;
            let b = logs(&cluster, "n28732", &database).await;
            a == behind && b.len() > behind.len()
        }
    })
    .await;
    let ahead = logs(&cluster, "n28732", &database).await;
    let tip = *ahead.last().unwrap();
    let tip_fence = fence_at(&cluster, "n28732", &database, tip).await;
    cluster.set_fault(&set, "n28731", None);
    cluster
        .hold_state("n28732", node_url("n28732"), true)
        .await
        .unwrap();
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("claim");
    let shots = cluster.snapshots();
    let mut next = row_item(0, "a");
    next.body = Body::new().upsert("row:0", serde_json::json!({ "n": 9 }));
    let commit = layout
        .write(Body::new(), vec![next])
        .await
        .expect("commit acks");
    commit_is_number(commit);
    assert_eq!(
        logs(&cluster, "n28731", &database).await,
        behind,
        ":28731 took an entry while :28732 was unseen"
    );
    assert_eq!(logs(&cluster, "n28732", &database).await, ahead);
    cluster
        .hold_state("n28732", node_url("n28732"), false)
        .await
        .unwrap();
    let database2 = database.clone();
    until("the tip is replayed and the queued commit lands", || {
        let cluster = &cluster;
        let database = database2.clone();
        let ahead = ahead.clone();
        async move {
            let a = logs(&cluster, "n28731", &database).await;
            let b = logs(&cluster, "n28732", &database).await;
            a == b && a.len() == ahead.len() + 1 && a.starts_with(&ahead)
        }
    })
    .await;
    let done = logs(&cluster, "n28731", &database).await;
    let new_lsn = *done.last().unwrap();
    assert_eq!(
        fence_at(&cluster, "n28731", &database, tip).await,
        tip_fence,
        "replayed tip fence"
    );
    assert_eq!(
        fence_at(&cluster, "n28732", &database, tip).await,
        tip_fence
    );
    let new_fence = fence_at(&cluster, "n28731", &database, new_lsn).await;
    assert!(
        new_fence > tip_fence,
        "new fence {new_fence} tip {tip_fence}"
    );
    assert_eq!(
        fence_at(&cluster, "n28732", &database, new_lsn).await,
        new_fence,
        "queued commit fence differs"
    );
    let row = q(&cluster, "n28731", &database, "SELECT * FROM row:0;").await;
    assert!(row.contains('9'), "{row}");
    assert_eq!(cluster.snapshots(), shots, "a refill or snapshot ran");
    finish(&cluster, &scratch).await;
}

async fn fence_at(cluster: &Cluster, node: &str, database: &str, lsn: i64) -> i64 {
    let text = q(
        cluster,
        node,
        database,
        &format!("SELECT VALUE fence FROM ONLY _repl_log:{lsn};"),
    )
    .await;
    text.chars()
        .filter(|c| c.is_ascii_digit() || *c == '-')
        .collect::<String>()
        .parse()
        .unwrap_or_else(|_| panic!("fence of {lsn}: {text}"))
}

/// One shard entry only on :28732, which Postgres then calls `lagging`;
/// :28731 is one behind and `in_sync`. Returns the layout (still holding the
/// lease), the shard set id, its database, and :28732's log.
async fn lagging_ahead_shard(cluster: &Cluster) -> (Layout, Scratch, String, String, Vec<i64>) {
    let (layout, scratch) = scratch(cluster, &[vec!["n28731", "n28732"]], None, None).await;
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .expect("both copies");
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    until("both copies hold the first entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let a = logs(cluster, "n28731", &database).await;
            !a.is_empty() && a == logs(cluster, "n28732", &database).await
        }
    })
    .await;
    let behind = logs(&cluster, "n28731", &database).await;
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnection));
    layout
        .write(Body::new(), vec![row_item(1, "b")])
        .await
        .expect("ack on :28732");
    until(":28732 is ahead and :28731 is lagging", || {
        let cluster = &cluster;
        let set = set.clone();
        let database = database.clone();
        let behind = behind.clone();
        async move {
            let a = logs(cluster, "n28731", &database).await;
            let b = logs(cluster, "n28732", &database).await;
            let lagging = cluster.copies(&set).await.map(|copies| {
                copies
                    .iter()
                    .any(|copy| copy.node_id == "n28731" && copy.state == "lagging")
            });
            lagging.unwrap_or(false) && a == behind && b.len() > behind.len()
        }
    })
    .await;
    let ahead = logs(&cluster, "n28732", &database).await;
    cluster.set_fault(&set, "n28731", None);
    cluster
        .upsert_copy(&set, "n28732", "lagging")
        .await
        .unwrap();
    cluster
        .upsert_copy(&set, "n28731", "in_sync")
        .await
        .unwrap();
    (layout, scratch, set, database, ahead)
}

/// The behind copy drops the fill, but the lagging-ahead reference still
/// answers. The claim keeps its tip: no downgrade, :28732 stays the live
/// target, and :28731 is filled once it answers again (N1).
#[tokio::test]
async fn a_failed_fill_keeps_an_answering_reference() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch, set, database, ahead) = lagging_ahead_shard(&cluster).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnection));
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("claim");
    let copies = cluster.copies(&set).await.unwrap();
    let state_of = |node: &str| {
        copies
            .iter()
            .find(|copy| copy.node_id == node)
            .unwrap()
            .state
            .clone()
    };
    assert_eq!(
        state_of("n28732"),
        "in_sync",
        "an answering reference was demoted"
    );
    assert_eq!(state_of("n28731"), "lagging");
    assert_eq!(
        logs(&cluster, "n28732", &database).await,
        ahead,
        "the reference tip moved"
    );
    layout
        .write(Body::new(), vec![row_item(2, "c")])
        .await
        .expect("next write");
    until("the next write lands on :28732 at the kept head", || {
        let cluster = &cluster;
        let database = database.clone();
        let ahead = ahead.clone();
        async move { logs(&cluster, "n28732", &database).await.len() > ahead.len() }
    })
    .await;
    cluster.set_fault(&set, "n28731", None);
    layout.catch_up(&set).await.expect("catch up :28731");
    assert_eq!(
        logs(&cluster, "n28731", &database).await,
        logs(&cluster, "n28732", &database).await,
        ":28731 was not filled once it answered again"
    );
    finish(&cluster, &scratch).await;
}

/// The lagging-ahead reference goes quiet during the claim's fill. The claim
/// does not keep its tip: the head is :28731's, :28732 is `failed` (left for
/// step 8, not flapped back `in_sync` by the probe), and the next write is
/// :28731's next lsn under the new fence (N2, N4).
#[tokio::test]
async fn a_gone_reference_abandons_the_tip() {
    let _guard = gate().await;
    let mut slow = config();
    slow.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, slow).await.expect("cluster");
    let (layout, scratch, set, database, ahead) = lagging_ahead_shard(&cluster).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnectionSlowOnce));
    let claim = {
        let cluster = cluster.clone();
        let set = set.clone();
        tokio::spawn(async move { cluster.claim(&set, "next").await })
    };
    // The claim promotes :28732 only after the fence phase chose its tip.
    // Once Postgres shows it `in_sync`, the fill is next: kill :28732 so the
    // fill fails and the reference is gone, and drop the cached connection
    // so the claim's reads fail fast instead of hanging on a dead socket.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let promoted = cluster
            .copies(&set)
            .await
            .map(|copies| {
                copies
                    .iter()
                    .any(|copy| copy.node_id == "n28732" && copy.state == "in_sync")
            })
            .unwrap_or(false);
        if promoted {
            break;
        }
        assert!(Instant::now() < deadline, "the claim never promoted :28732");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let killed = Killed::search_1();
    cluster.disconnect("n28732").await;
    let next = claim.await.unwrap().expect("claim").expect("lease");
    // The slow fault may be unconsumed if the source read failed first.
    cluster.set_fault(&set, "n28731", None);
    let copies = cluster.copies(&set).await.unwrap();
    let state_of = |node: &str| {
        copies
            .iter()
            .find(|copy| copy.node_id == node)
            .unwrap()
            .state
            .clone()
    };
    assert_eq!(
        state_of("n28732"),
        "failed",
        "the abandoned tip was not quarantined"
    );
    assert_eq!(state_of("n28731"), "in_sync");
    let sent = cluster.sends_to(&set, "n28732");
    assert_eq!(
        next.write(
            &set,
            Body::new().upsert("row:9", serde_json::json!({ "n": 9 })),
            "t"
        )
        .await
        .unwrap(),
        2,
        "the head stayed on the dead reference"
    );
    assert_eq!(
        cluster.sends_to(&set, "n28732"),
        sent,
        "a quarantined copy got a send"
    );
    killed.start();
    wait_port(28732);
    cluster.disconnect("n28732").await;
    let old_fence: i64 = q(
        &cluster,
        "n28732",
        &database,
        "SELECT VALUE fence FROM ONLY _repl_log:2;",
    )
    .await
    .trim()
    .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
    .parse()
    .unwrap_or(0);
    assert_eq!(old_fence, 1, ":28732's abandoned entry was touched");
    let new_fence: i64 = q(
        &cluster,
        "n28731",
        &database,
        "SELECT VALUE fence FROM ONLY _repl_log:2;",
    )
    .await
    .trim()
    .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
    .parse()
    .unwrap_or(0);
    assert_eq!(
        new_fence, 2,
        ":28731 did not write the entry under the new fence"
    );
    assert_eq!(
        logs(&cluster, "n28732", &database).await,
        ahead,
        ":28732's log changed while quarantined"
    );
    finish(&cluster, &scratch).await;
}

/// Write path does not dial. With the probe timer off: 50 writes across both
/// shards open no new connection and change no copy state. Then :28732 is
/// paused; writes keep acking on :28731 without dialing or waiting for it.
#[tokio::test]
async fn write_path_does_not_dial() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    for n in 0..4 {
        layout
            .write(Body::new(), vec![row_item(n, "steady")])
            .await
            .expect("warm-up");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let dials = cluster.dials();
    let maps: Vec<_> = {
        let mut out = Vec::new();
        for shard in &scratch.shards {
            out.push(cluster.fingerprint(&shard.set_id).await.unwrap());
        }
        out
    };
    let mut last = 0;
    for n in 0..50_i64 {
        last = layout
            .write(
                Body::new(),
                vec![row_item(2 * n, "steady"), row_item(2 * n + 1, "steady")],
            )
            .await
            .expect("steady write");
    }
    assert_eq!(
        cluster.dials(),
        dials,
        "the write path opened new connections"
    );
    for (shard, before) in scratch.shards.iter().zip(&maps) {
        assert_eq!(
            &cluster.fingerprint(&shard.set_id).await.unwrap(),
            before,
            "{} changed copy state",
            shard.set_id
        );
    }
    for shard in &scratch.shards {
        let database = shard.database.clone();
        until("both copies reach the last commit", || {
            let cluster = &cluster;
            let database = database.clone();
            async move {
                let mut both = true;
                for node in ["n28731", "n28732"] {
                    let cursor = q(
                        cluster,
                        node,
                        &database,
                        "SELECT commit FROM _layout:cursor;",
                    )
                    .await;
                    both &= cursor.contains(&last.to_string());
                }
                both
            }
        })
        .await;
    }

    // A slow copy: :28732 stops answering mid-stream. It is still `in_sync`
    // with a lower position. Writes keep acking on :28731, and the write path
    // does not dial the paused node or wait for it.
    let dials = cluster.dials();
    {
        let _paused = pause(&["surreal-search-1"]);
        let started = Instant::now();
        for n in 0..10_i64 {
            let one = Instant::now();
            layout
                .write(
                    Body::new(),
                    vec![row_item(2 * n, "steady"), row_item(2 * n + 1, "steady")],
                )
                .await
                .expect("write with a paused copy");
            assert!(
                one.elapsed() < Duration::from_secs(2),
                "write {n} waited on the paused copy: {:?}",
                one.elapsed()
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            cluster.dials(),
            dials,
            "the write path dialed the paused node"
        );
    }
    wait_port(28732);
    finish(&cluster, &scratch).await;
}

/// Paged reads: with `REPL_CATCHUP_BATCH` = 2, a refill reads `_layout_item`
/// over several key pages and a reopened layout rebuilds its queue from
/// `_layout_commit` over several lsn slices. No item or commit is skipped or
/// applied twice.
#[tokio::test]
async fn paged_reads() {
    let _guard = gate().await;
    let mut small = config();
    small.catchup_batch = 2;
    let cluster = Cluster::connect(&world().pg, small).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;

    let items: Vec<Item> = (0..9)
        .map(|key| row_item(key, &format!("k{key}")))
        .collect();
    layout.write(Body::new(), items).await.expect("items");
    for node in ["n28731", "n28732"] {
        remove_database(
            &cluster,
            node,
            node_url(node),
            NS,
            &scratch.shards[0].database,
        )
        .await
        .unwrap();
    }
    layout.refill(0).await.expect("refill");
    for node in ["n28731", "n28732"] {
        let rows = q(
            &cluster,
            node,
            &scratch.shards[0].database,
            "SELECT VALUE n FROM row;",
        )
        .await;
        for key in [0, 2, 4, 6, 8] {
            assert!(
                rows.contains(&key.to_string()),
                "{node} refill skipped key {key}: {rows}"
            );
        }
        assert!(
            !rows.contains('1') && !rows.contains('3'),
            "{node} odd key: {rows}"
        );
    }

    let paused = pause(&["surreal-search-0", "surreal-search-1"]);
    let mut last = 0;
    for n in 1..=5 {
        let mut item = row_item(1, "k1");
        item.body = Body::new().upsert("row:1", serde_json::json!({ "n": 100 + n }));
        last = layout.write(Body::new(), vec![item]).await.expect("queued");
    }
    let db_id = scratch.db_id.clone();
    drop(layout);
    drop(paused);
    wait_port(28731);
    wait_port(28732);
    let layout = Layout::open(cluster.clone(), &db_id, "holder", None)
        .await
        .expect("reopen");
    let database = scratch.shards[1].database.clone();
    until("five queued commits on shard 1", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let mut both = true;
            for node in ["n28731", "n28732"] {
                let cursor = q(
                    cluster,
                    node,
                    &database,
                    "SELECT commit FROM _layout:cursor;",
                )
                .await;
                both &= cursor.contains(&last.to_string());
            }
            both
        }
    })
    .await;
    for node in ["n28731", "n28732"] {
        let row = q(&cluster, node, &database, "SELECT VALUE n FROM row:1;").await;
        assert!(row.contains("105"), "{node} row:1 {row}");
    }
    drop(layout);
    finish(&cluster, &scratch).await;
}

/// Refused shard copy: :28732's copy of shard 0 rejects a body :28731
/// committed (its database has a field assertion the body breaks). Shards ack
/// on 1, so the write returns. The copy is `refused` (recover.md step 3): over
/// 3 s at a 200 ms probe it is sent nothing, an explicit catch-up does not
/// send to it either, and later writes ack on :28731 without it. Its repair
/// is recover.md step 8 ("Shard refused").
#[tokio::test]
async fn refused_shard_copy_is_left_alone() {
    let _guard = gate().await;
    let mut fast = config();
    fast.probe = Duration::from_millis(200);
    let cluster = Cluster::connect(&world().pg, fast).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    layout
        .write(Body::new(), vec![row_item(4, "k4")])
        .await
        .expect("warm-up");
    q(
        &cluster,
        "n28732",
        &database,
        "DEFINE FIELD OVERWRITE n ON row TYPE int ASSERT $value < 100;",
    )
    .await;

    let mut big = row_item(0, "k0");
    big.body = Body::new().upsert("row:0", serde_json::json!({ "n": 500 }));
    layout
        .write(Body::new(), vec![big])
        .await
        .expect("acked on :28731");
    until("n28732 refused", || {
        let cluster = &cluster;
        let set = set.clone();
        async move {
            cluster
                .copies(&set)
                .await
                .map(|copies| {
                    copies
                        .iter()
                        .any(|c| c.node_id == "n28732" && c.state == "refused")
                })
                .unwrap_or(false)
        }
    })
    .await;

    let sent = cluster.sends_to(&set, "n28732");
    let rejected = layout.rejected_replays();
    tokio::time::sleep(Duration::from_secs(3)).await;
    layout.catch_up(&set).await.unwrap();
    let ok = layout
        .write(Body::new(), vec![row_item(2, "k2")])
        .await
        .expect("writes continue on :28731");
    assert!(ok > 0);
    assert_eq!(
        cluster.sends_to(&set, "n28732"),
        sent,
        "a refused copy got a resend, a catch-up, or a live entry"
    );
    assert_eq!(layout.rejected_replays(), rejected, "no retry loop");
    let copies = cluster.copies(&set).await.unwrap();
    assert!(
        copies
            .iter()
            .any(|c| c.node_id == "n28732" && c.state == "refused"),
        "{copies:?}"
    );
    assert_eq!(cluster.health(&set).await.unwrap(), Health::Yellow);
    let rows = q(&cluster, "n28731", &database, "SELECT VALUE n FROM row;").await;
    assert!(rows.contains("500") && rows.contains('2'), "n28731 {rows}");
    finish(&cluster, &scratch).await;
}

/// Lease before schema: a second process that cannot claim the commit set's
/// lease opens nothing. Its `schema` hook is never called, so it writes no DDL
/// to any copy.
#[tokio::test]
async fn lease_before_schema() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let other = Arc::new(Hooks {
        rebuilds: AtomicUsize::new(0),
        lost: AtomicUsize::new(0),
        schema_calls: AtomicUsize::new(0),
        schema: vec!["DEFINE TABLE IF NOT EXISTS intruder SCHEMAFULL;".into()],
    });
    let err = Layout::open(
        cluster.clone(),
        &scratch.db_id,
        "other",
        Some(other.clone()),
    )
    .await
    .err()
    .expect("the lease is held");
    assert!(err.to_string().contains("lease is held"), "{err:#}");
    assert_eq!(
        other.schema_calls.load(Ordering::SeqCst),
        0,
        "a process without the lease ran the schema hook"
    );
    for shard in &scratch.shards {
        for node in ["n28731", "n28732"] {
            let info = q(&cluster, node, &shard.database, "INFO FOR DB;").await;
            assert!(
                !info.contains("intruder"),
                "{node} {}: {info}",
                shard.database
            );
        }
    }
    drop(layout);
    finish(&cluster, &scratch).await;
}

/// Read timeout: both copies of every shard stop answering while still
/// `in_sync`. A read lists each shard with reason `timeout` within the shard
/// timeout per copy, not `behind`, and reads again once they answer.
#[tokio::test]
async fn read_timeout() {
    let _guard = gate().await;
    let mut short = config();
    short.shard_timeout = Duration::from_millis(500);
    let cluster = Cluster::connect(&world().pg, short).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(0, "r0"), row_item(1, "r1")])
        .await
        .unwrap();
    let whole = layout.read("SELECT * FROM row", None).await.unwrap();
    assert!(whole.partial.is_empty(), "{whole:?}");
    {
        let _paused = pause(&["surreal-search-0", "surreal-search-1"]);
        let started = Instant::now();
        let read = layout.read("SELECT * FROM row", None).await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        for shard in 0..2 {
            assert!(
                read.partial
                    .iter()
                    .any(|part| part.shard == shard && part.reason == "timeout"),
                "{read:?}"
            );
        }
    }
    wait_port(28731);
    wait_port(28732);
    until("reads answer again", || {
        let layout = &layout;
        async move {
            layout
                .read("SELECT * FROM row", None)
                .await
                .map(|read| read.partial.is_empty())
                .unwrap_or(false)
        }
    })
    .await;
    finish(&cluster, &scratch).await;
}

/// One in flight with catch-up: writes run without pause while :28732 is
/// paused, resumes, and is caught up. Counting catch-up sends with lane sends,
/// no copy ever has two entries in flight, and both copies end at the head.
///
/// Catch-up runs on the copy's lane (recover.md step 1), so this holds.
#[tokio::test]
async fn one_in_flight_with_catch_up() {
    let _guard = gate().await;
    let mut fast = config();
    fast.probe = Duration::from_millis(100);
    let cluster = Cluster::connect(&world().pg, fast).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let done = std::sync::atomic::AtomicBool::new(false);
    let writes = async {
        let mut n = 0_i64;
        let mut last = 0;
        while !done.load(Ordering::Relaxed) {
            last = layout
                .write(Body::new(), vec![row_item(n % 8, &format!("k{}", n % 8))])
                .await
                .expect("write");
            n += 1;
        }
        last
    };
    let faults = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        {
            let _paused = pause(&["surreal-search-1"]);
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        done.store(true, Ordering::Relaxed);
    };
    let (last, ()) = tokio::join!(writes, faults);
    wait_port(28732);
    for shard in &scratch.shards {
        let database = shard.database.clone();
        until("both copies at the last commit", || {
            let cluster = &cluster;
            let layout = &layout;
            let set_id = shard.set_id.clone();
            let database = database.clone();
            async move {
                let _ = layout.catch_up(&set_id).await;
                let mut both = true;
                for node in ["n28731", "n28732"] {
                    let cursor = q(
                        cluster,
                        node,
                        &database,
                        "SELECT commit FROM _layout:cursor;",
                    )
                    .await;
                    both &= cursor.contains(&last.to_string());
                }
                both
            }
        })
        .await;
        for node in ["n28731", "n28732"] {
            let peak = layout.peak_in_flight(&shard.set_id, node).await;
            assert!(
                peak <= 1,
                "{node} {} had {peak} entries in flight at once",
                shard.set_id
            );
        }
    }
    finish(&cluster, &scratch).await;
}

/// Refill tail: a commit lands after the refill read `L0`. With the pump held,
/// only the refill's own "apply the commits after `L0`" pass can bring that
/// commit to the refilled shard: both copies end with its body and its cursor.
#[tokio::test]
async fn refill_applies_commits_after_l0() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(0, "k0"), row_item(2, "k2")])
        .await
        .unwrap();
    for node in ["n28731", "n28732"] {
        remove_database(
            &cluster,
            node,
            node_url(node),
            NS,
            &scratch.shards[0].database,
        )
        .await
        .unwrap();
    }
    layout.hold_pump(true);
    layout.hold_refill(true);
    let refill = layout.refill(0);
    let late = async {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !layout.refill_waiting() {
            assert!(Instant::now() < deadline, "refill never reached L0");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut item = row_item(2, "k2");
        item.body = Body::new().upsert("row:2", serde_json::json!({ "n": 222 }));
        let commit = layout
            .write(Body::new(), vec![item])
            .await
            .expect("late commit");
        layout.hold_refill(false);
        commit
    };
    let (filled, late) = tokio::join!(refill, late);
    filled.expect("refill");
    // Shard ack is 1, so refill returns when one copy has the tail. The other
    // copy is still applying that entry on its lane.
    let late_s = late.to_string();
    for node in ["n28731", "n28732"] {
        let database = scratch.shards[0].database.clone();
        until(&format!("{node} cursor reaches {late}"), || {
            let cluster = &cluster;
            let database = database.clone();
            let late_s = late_s.clone();
            async move {
                q(
                    cluster,
                    node,
                    &database,
                    "SELECT VALUE commit FROM _layout:cursor;",
                )
                .await
                .contains(&late_s)
            }
        })
        .await;
        let database = &scratch.shards[0].database;
        let cursor = q(
            &cluster,
            node,
            database,
            "SELECT VALUE commit FROM _layout:cursor;",
        )
        .await;
        assert!(
            cursor.contains(&late_s),
            "{node} cursor {cursor} did not reach the commit after L0 ({late})"
        );
        let row = q(&cluster, node, database, "SELECT VALUE n FROM row:2;").await;
        assert!(row.contains("222"), "{node} row:2 {row}");
        let kept = q(&cluster, node, database, "SELECT VALUE n FROM row:0;").await;
        assert!(kept.contains('0'), "{node} row:0 {kept}");
    }
    layout.hold_pump(false);
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn one_copy_down() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731"]],
        None,
        None,
    )
    .await;
    let paused = pause(&["surreal-search-1"]);
    let commit = layout
        .write(Body::new(), vec![row_item(0, "solo")])
        .await
        .expect("commit");
    commit_is_number(commit);
    let on_a = q(
        &cluster,
        "n28731",
        &scratch.shards[0].database,
        "SELECT * FROM row;",
    )
    .await;
    assert!(on_a.contains("solo") || on_a.contains("row:0"), "{on_a}");
    until("n28732 lagging", || {
        let cluster = cluster.clone();
        let set_id = scratch.shards[0].set_id.clone();
        async move {
            cluster
                .copies(&set_id)
                .await
                .ok()
                .and_then(|copies| {
                    copies
                        .into_iter()
                        .find(|copy| copy.node_id == "n28732")
                        .map(|copy| copy.state == "lagging")
                })
                .unwrap_or(false)
        }
    })
    .await;
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await.len(), 1);
    drop(paused);
    wait_port(28732);
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn item_table_collision_and_delete() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731"], vec!["n28732"]], None, None).await;
    let commit = layout
        .write(Body::new(), vec![row_item(4, "kept")])
        .await
        .unwrap();
    commit_is_number(commit);
    let row = q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        "SELECT * FROM _layout_item:4;",
    )
    .await;
    for field in ["kept", "job", "row:4", &commit.to_string()] {
        assert!(row.contains(field), "{field} missing in {row}");
    }
    let before = logs(&cluster, "g8000", &scratch.commit_db).await;
    let err = layout
        .write(
            Body::new().statement("THROW \"nope\";").unwrap(),
            vec![row_item(8, "absent")],
        )
        .await
        .expect_err("throw");
    assert!(!err.to_string().contains("shard"), "{err}");
    let missed = q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        "SELECT * FROM _layout_item:8;",
    )
    .await;
    assert!(!missed.contains("absent"), "{missed}");
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await, before);

    let err = layout
        .write(Body::new(), vec![row_item(4, "other")])
        .await
        .expect_err("collision");
    assert!(err.to_string().contains("key collision"), "{err}");
    assert!(!err.to_string().contains("shard"), "{err}");
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await, before);
    let still = q(
        &cluster,
        "n28731",
        &scratch.shards[0].database,
        "SELECT * FROM row;",
    )
    .await;
    assert!(still.contains("kept") || still.contains("row:4"), "{still}");

    let mut gone = row_item(4, "kept");
    gone.delete = true;
    let deleted = layout.write(Body::new(), vec![gone]).await.unwrap();
    commit_is_number(deleted);
    let item = q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        "SELECT * FROM _layout_item:4;",
    )
    .await;
    assert!(!item.contains("kept"), "{item}");
    let shard = q(
        &cluster,
        "n28731",
        &scratch.shards[0].database,
        "SELECT * FROM row:4;",
    )
    .await;
    assert!(!shard.contains("kept"), "{shard}");
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn cursor_and_fresh_read() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["g8000"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let first = layout
        .write(Body::new(), vec![row_item(0, "c0"), row_item(1, "c1")])
        .await
        .unwrap();
    let cursor = q(
        &cluster,
        "g8000",
        &scratch.shards[0].database,
        "SELECT * FROM _layout:cursor;",
    )
    .await;
    assert!(cursor.contains(&first.to_string()), "{cursor}");
    let lag = layout.lag().await.unwrap();
    assert!(lag.iter().all(|row| row.behind == 0), "{lag:?}");
    let even = layout
        .write(Body::new(), vec![row_item(4, "idle")])
        .await
        .unwrap();
    let lag = layout.lag().await.unwrap();
    assert!(lag.iter().all(|row| row.behind == 0), "idle shard {lag:?}");
    let on_a = q(
        &cluster,
        "n28731",
        &scratch.shards[1].database,
        "SELECT * FROM _layout:cursor;",
    )
    .await;
    let on_b = q(
        &cluster,
        "n28732",
        &scratch.shards[1].database,
        "SELECT * FROM _layout:cursor;",
    )
    .await;
    assert!(
        on_a.contains(&even.to_string()) || on_b.contains(&even.to_string()),
        "idle cursor {even} a={on_a} b={on_b}"
    );

    let paused = pause(&["surreal-search-0", "surreal-search-1"]);
    let last = layout
        .write(Body::new(), vec![row_item(2, "c2"), row_item(3, "c3")])
        .await
        .unwrap();
    let lag = layout.lag().await.unwrap();
    assert!(
        lag.iter().find(|row| row.shard == 1).unwrap().behind > 0,
        "{lag:?}"
    );
    let read = layout.read("SELECT * FROM row;", Some(last)).await.unwrap();
    assert!(
        read.partial
            .iter()
            .any(|part| part.shard == 1 && part.reason == "behind"),
        "{read:?}"
    );
    drop(paused);
    wait_port(28731);
    wait_port(28732);
    until("shard 1 caught up", || {
        let layout = &layout;
        let set = scratch.shards[1].set_id.clone();
        async move {
            let _ = layout.catch_up(&set).await;
            layout
                .lag()
                .await
                .map(|rows| rows.iter().all(|row| row.behind == 0))
                .unwrap_or(false)
        }
    })
    .await;
    let read = layout.read("SELECT * FROM row;", Some(last)).await.unwrap();
    assert!(read.partial.is_empty(), "{read:?}");
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn schema_reaches_a_copy_that_was_down() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let hooks = Arc::new(Hooks {
        rebuilds: AtomicUsize::new(0),
        lost: AtomicUsize::new(0),
        schema_calls: AtomicUsize::new(0),
        schema: vec![
            "DEFINE TABLE IF NOT EXISTS probe SCHEMAFULL;".into(),
            "DEFINE FIELD IF NOT EXISTS n ON probe TYPE int;".into(),
        ],
    });
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731"]],
        None,
        Some(hooks.clone()),
    )
    .await;
    for node in ["n28731", "n28732"] {
        let info = q(
            &cluster,
            node,
            &scratch.shards[0].database,
            "INFO FOR TABLE probe;",
        )
        .await;
        assert!(info.to_ascii_lowercase().contains('n'), "{node} {info}");
        assert!(logs(&cluster, node, &scratch.shards[0].database)
            .await
            .is_empty());
    }
    let paused = pause(&["surreal-search-1"]);
    let lsn = layout
        .define_on(
            &scratch.shards[0].set_id,
            &["DEFINE FIELD IF NOT EXISTS extra ON probe TYPE string;".into()],
        )
        .await
        .unwrap();
    assert_eq!(
        logs(&cluster, "n28731", &scratch.shards[0].database).await,
        vec![lsn]
    );
    drop(paused);
    wait_port(28732);
    layout.catch_up(&scratch.shards[0].set_id).await.unwrap();
    let info = q(
        &cluster,
        "n28732",
        &scratch.shards[0].database,
        "INFO FOR TABLE probe;",
    )
    .await;
    assert!(info.contains("extra"), "{info}");
    assert_eq!(
        logs(&cluster, "n28732", &scratch.shards[0].database)
            .await
            .len(),
        1
    );
    assert_eq!(hooks.rebuilds.load(Ordering::SeqCst), 0);
    assert_eq!(hooks.lost.load(Ordering::SeqCst), 0);
    finish(&cluster, &scratch).await;
}

/// Wiped log kept, on a layout shard: :28732 loses the shard database while
/// the log still starts at 1. Catch-up replays from 1. Owner schema must run
/// before those UPSERTs, or `heading` is schemaless and `@@` fails.
#[tokio::test]
async fn wiped_log_kept_on_a_layout_shard() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let hooks = Arc::new(Hooks {
        rebuilds: AtomicUsize::new(0),
        lost: AtomicUsize::new(0),
        schema_calls: AtomicUsize::new(0),
        schema: vec![
            "DEFINE TABLE IF NOT EXISTS heading SCHEMAFULL;".into(),
            "DEFINE FIELD IF NOT EXISTS text ON heading TYPE string;".into(),
            "DEFINE FIELD IF NOT EXISTS body ON heading TYPE string;".into(),
            "DEFINE ANALYZER IF NOT EXISTS wiki TOKENIZERS class FILTERS lowercase, ascii;"
                .into(),
            "DEFINE INDEX IF NOT EXISTS heading_text ON heading FIELDS text, body SEARCH ANALYZER wiki BM25;".into(),
        ],
    });
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"]],
        None,
        Some(hooks.clone()),
    )
    .await;
    let token = "wipedtoken";
    layout
        .write(Body::new(), vec![heading_item(token)])
        .await
        .unwrap();
    until("heading on both copies", || {
        let cluster = cluster.clone();
        let database = scratch.shards[0].database.clone();
        async move {
            for node in ["n28731", "n28732"] {
                let text = raw(
                    &cluster,
                    node,
                    node_url(node),
                    NS,
                    &database,
                    "SELECT * FROM heading;",
                )
                .await
                .unwrap_or_default();
                if !text.to_ascii_lowercase().contains(token) {
                    return false;
                }
            }
            true
        }
    })
    .await;
    remove_database(
        &cluster,
        "n28732",
        node_url("n28732"),
        NS,
        &scratch.shards[0].database,
    )
    .await
    .unwrap();
    layout
        .write(Body::new(), vec![heading_item(token)])
        .await
        .unwrap();
    until(":28732 replayed from 1 with heading_text", || {
        let cluster = cluster.clone();
        let set_id = scratch.shards[0].set_id.clone();
        let database = scratch.shards[0].database.clone();
        async move {
            let copies = cluster.copies(&set_id).await.unwrap_or_default();
            if !copies
                .iter()
                .any(|copy| copy.node_id == "n28732" && copy.state == "in_sync")
            {
                return false;
            }
            let info = raw(
                &cluster,
                "n28732",
                node_url("n28732"),
                NS,
                &database,
                "INFO FOR TABLE heading;",
            )
            .await
            .unwrap_or_default();
            if !info.contains("heading_text") {
                return false;
            }
            let hits = raw(
                &cluster,
                "n28732",
                node_url("n28732"),
                NS,
                &database,
                &format!("SELECT * FROM heading WHERE text @1@ '{token}';"),
            )
            .await
            .unwrap_or_default();
            hits.to_ascii_lowercase().contains(token)
        }
    })
    .await;
    let reads = layout.catch_up_reads(&scratch.shards[0].set_id).await;
    assert_eq!(
        reads.first().map(|(from, _)| *from),
        Some(1),
        "replay from 1: {reads:?}"
    );
    assert_eq!(
        cluster.snapshots(),
        0,
        "a log that starts at 1 is replayed, not snapshotted"
    );
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn empty_shard_refills_from_the_commit_set() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let hooks = Arc::new(Hooks {
        rebuilds: AtomicUsize::new(0),
        lost: AtomicUsize::new(0),
        schema_calls: AtomicUsize::new(0),
        schema: Vec::new(),
    });
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        Some(hooks.clone()),
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(0, "even"), row_item(1, "odd")])
        .await
        .unwrap();
    let sibling_before = logs(&cluster, "n28731", &scratch.shards[1].database).await;
    for node in ["n28731", "n28732"] {
        remove_database(
            &cluster,
            node,
            node_url(node),
            NS,
            &scratch.shards[0].database,
        )
        .await
        .unwrap();
    }
    layout.refill(0).await.expect("refill");
    let restored = q(
        &cluster,
        "n28731",
        &scratch.shards[0].database,
        "SELECT * FROM row;",
    )
    .await;
    assert!(
        restored.contains("even") || restored.contains("row:0"),
        "{restored}"
    );
    assert!(!restored.contains("odd"), "{restored}");
    let sibling_after = logs(&cluster, "n28731", &scratch.shards[1].database).await;
    assert_eq!(sibling_before, sibling_after);
    assert_eq!(hooks.rebuilds.load(Ordering::SeqCst), 0);
    assert_eq!(hooks.lost.load(Ordering::SeqCst), 0);
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn dual_layout() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[
            vec!["n28731"],
            vec!["n28731"],
            vec!["n28732"],
            vec!["n28732"],
        ],
        Some(4),
        None,
    )
    .await;
    let commit = layout
        .write(Body::new(), vec![row_item(2, "both")])
        .await
        .unwrap();
    commit_is_number(commit);
    let a = q(
        &cluster,
        "n28731",
        &scratch.shards[0].database,
        "SELECT * FROM row;",
    )
    .await;
    let b = q(
        &cluster,
        "n28732",
        &scratch.shards[2].database,
        "SELECT * FROM row;",
    )
    .await;
    assert!(a.contains("both") || a.contains("row:2"), "{a}");
    assert!(b.contains("both") || b.contains("row:2"), "{b}");
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn entry_limit_live() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731"], vec!["n28732"]], None, None).await;
    let items: Vec<Item> = (0..300)
        .map(|n| row_item(n * 2, &format!("i{n}")))
        .collect();
    let commit = layout.write(Body::new(), items).await.expect("commit");
    commit_is_number(commit);
    let commit_ids = logs(&cluster, "g8000", &scratch.commit_db).await;
    assert_eq!(commit_ids.len(), 2, "{commit_ids:?}");
    assert_eq!(commit_ids.iter().copied().max(), Some(commit));
    for id in &commit_ids {
        let text = q(
            &cluster,
            "g8000",
            &scratch.commit_db,
            &format!("SELECT * FROM _repl_log:{id};"),
        )
        .await;
        let upserts = text.matches("UPSERT _layout_item:").count();
        assert!(upserts <= 256 && upserts > 0, "{id} has {upserts}");
        assert!(text.len() < 4 * 1024 * 1024, "{id} is {} bytes", text.len());
    }
    let ids = logs(&cluster, "n28731", &scratch.shards[0].database).await;
    assert_eq!(ids.len(), 2, "{ids:?}");
    for id in ids {
        let text = q(
            &cluster,
            "n28731",
            &scratch.shards[0].database,
            &format!("SELECT * FROM _repl_log:{id};"),
        )
        .await;
        let upserts = text.matches("UPSERT row:").count();
        assert!(upserts <= 256, "{id} has {upserts}");
        assert!(text.len() < 4 * 1024 * 1024, "{id} is {} bytes", text.len());
    }
    finish(&cluster, &scratch).await;
}

#[tokio::test]
async fn queued_delete_survives_restart() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["g8000"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    layout
        .write(Body::new(), vec![row_item(1, "gone")])
        .await
        .unwrap();
    until("row exists", || {
        let cluster = &cluster;
        let db = scratch.shards[1].database.clone();
        async move {
            let a = q(cluster, "n28731", &db, "SELECT * FROM row:1;").await;
            let b = q(cluster, "n28732", &db, "SELECT * FROM row:1;").await;
            a.contains("row:1") || b.contains("row:1")
        }
    })
    .await;
    let paused = pause(&["surreal-search-0", "surreal-search-1"]);
    let mut gone = row_item(1, "gone");
    gone.delete = true;
    layout.write(Body::new(), vec![gone]).await.unwrap();
    let before = logs(&cluster, "g8000", &scratch.commit_db).await;
    assert_eq!(before.len(), 2, "{before:?}");
    let db_id = scratch.db_id.clone();
    drop(layout);
    drop(paused);
    wait_port(28731);
    wait_port(28732);
    let layout = Layout::open(cluster.clone(), &db_id, "holder", None)
        .await
        .expect("reopen");
    until("delete applied from the commit list", || {
        let cluster = &cluster;
        let db = scratch.shards[1].database.clone();
        async move {
            let a = q(cluster, "n28731", &db, "SELECT * FROM row:1;").await;
            let b = q(cluster, "n28732", &db, "SELECT * FROM row:1;").await;
            !a.contains("row:1") && !b.contains("row:1")
        }
    })
    .await;
    assert_eq!(logs(&cluster, "g8000", &scratch.commit_db).await, before);
    finish(&cluster, &scratch).await;
    drop(layout);
}

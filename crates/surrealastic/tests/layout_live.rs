//! Step 5 live checks. Profile `graph` and a scratch Postgres.
//! `cargo test -p surrealastic --test layout_live --features fault`
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use surrealastic::{
    built_databases, homes, log_ids, raw, remove_database, shard_set_id, Body, BoxFut, Cluster,
    Config, Fault, Health, Item, Layout, LayoutRow, Member, Monitor, NodeState, Owner, SetRow,
    SnapshotStage,
};
use tokio::task::JoinHandle;

mod common;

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

/// `compose up --wait` for both search nodes, over a container Docker still
/// reports `unhealthy` (`common::compose_up_wait`). Any other failure stops
/// the run.
fn compose_up_search() {
    common::compose_up(&["surreal-search-0", "surreal-search-1"], 300, "search");
}

/// The third search node (:28733), as `compose_up_search`.
fn compose_up_search_2() {
    common::compose_up(&["surreal-search-2"], 300, "search-2");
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
    let up = common::compose_up_wait(&["surreal-graph"], 120);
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
        compose_up_search();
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

/// Starts the container and waits until it answers, so the next test (or
/// the next run's `compose up --wait`) does not meet a node still booting.
impl Drop for Killed {
    fn drop(&mut self) {
        let _ = docker(&["start", &self.0]);
        // No panic here: a drop during unwinding would abort the run.
        let _ = port_ready(28732);
    }
}

fn wait_port(port: u16) {
    assert!(port_ready(port), ":{port} did not become healthy");
}

/// Up to 30 s for `/health` on `port` to answer.
fn port_ready(port: u16) -> bool {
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
    fn lost<'a>(
        &'a self,
        _set: &'a str,
        _tags: &'a [String],
        _items: &'a [String],
    ) -> BoxFut<'a, anyhow::Result<()>> {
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
    scratch_with(cluster, &["g8000"], homes, next, owner).await
}

/// `scratch`, with the commit set's copies on `commit_nodes`.
async fn scratch_with(
    cluster: &Cluster,
    commit_nodes: &[&'static str],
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
            copies: commit_nodes.len() as i32,
            ack: 1,
            lease: lease.clone(),
        })
        .await
        .unwrap();
    for node in commit_nodes {
        cluster
            .upsert_copy(&commit_set, node, "in_sync")
            .await
            .unwrap();
    }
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
    for node in ["g8000", "n28731", "n28732"] {
        let _ = remove_database(cluster, node, node_url(node), NS, &scratch.commit_db).await;
    }
    for shard in &scratch.shards {
        for node in &shard.nodes {
            let _ = remove_database(cluster, node, node_url(node), NS, &shard.database).await;
            for name in built_databases(cluster, node, node_url(node), NS, &shard.database)
                .await
                .unwrap_or_default()
            {
                let _ = remove_database(cluster, node, node_url(node), NS, &name).await;
            }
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

/// `database` is the set's name. A refill builds a copy in its second
/// database and switches to it, so the query goes to the one that copy serves.
async fn q(cluster: &Cluster, node: &str, database: &str, sql: &str) -> String {
    let database = cluster.live_database(node, database).await;
    raw(cluster, node, node_url(node), NS, &database, sql)
        .await
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
}

async fn logs(cluster: &Cluster, node: &str, database: &str) -> Vec<i64> {
    let database = cluster.live_database(node, database).await;
    log_ids(cluster, node, node_url(node), NS, &database, 1, 500)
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
/// matches while an earlier lsn does not is `failed`, and the reference tail
/// is not replayed onto it (M1). It is then refilled from the commit set
/// after the claim returns (H1, review H9).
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
    // Hold the refill the claim queues for the divergent copy, so the copy
    // can be read as the claim left it.
    cluster.hold_switch(true);
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "diverge", None)
        .await
        .expect("claim");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cluster.switch_waiting() {
        assert!(
            Instant::now() < deadline,
            "the divergent copy was not refilled"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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
    assert_eq!(behind.reason.as_deref(), Some("divergent"), "review D7");
    // H1: the divergent copy is refilled from the commit set, not from the
    // reference's log. It keeps only the `base` checkpoint at the head.
    cluster.hold_switch(false);
    until(":28732 is refilled", || {
        let cluster = &cluster;
        let set = set.clone();
        let database = database.clone();
        async move {
            let in_sync = cluster
                .copies(&set)
                .await
                .map(|copies| {
                    copies
                        .iter()
                        .any(|c| c.node_id == "n28732" && c.state == "in_sync")
                })
                .unwrap_or(false);
            in_sync && logs(cluster, "n28732", &database).await == vec![4]
        }
    })
    .await;
    let rows = q(&cluster, "n28732", &database, "SELECT VALUE id FROM row;").await;
    for key in 0..4 {
        assert!(
            rows.contains(&format!("row:{key}")),
            ":28732 lacks row:{key}: {rows}"
        );
    }
    assert_eq!(logs(&cluster, "n28731", &database).await, vec![1, 2, 3, 4]);
    layout
        .write(Body::new(), vec![row_item(4, "e")])
        .await
        .expect("next write");
    until("the next write reaches both copies", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            logs(cluster, "n28731", &database).await.last() == Some(&5)
                && logs(cluster, "n28732", &database).await == vec![4, 5]
        }
    })
    .await;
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
    // Commit 2 reached the shard only on :28732. The queue starts after the
    // highest cursor, so :28731 has it only if it replayed :28732's tip.
    let tip_row = q(&cluster, "n28731", &database, "SELECT * FROM row:1;").await;
    assert!(
        tip_row.contains("row:1"),
        ":28731 lost the commit only :28732 held: {tip_row}"
    );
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

/// review M12: the first fill pass keeps the lagging-ahead reference's tip,
/// because :28731 itself refused the fill while :28732 still answered (N1).
/// :28732 then dies before the recheck. The claim abandons that tip the same
/// way the first pass would: it returns, the head is :28731's, :28732 is
/// `failed`, and the next write is :28731's next lsn.
#[tokio::test]
async fn a_reference_gone_before_the_recheck_abandons_the_tip() {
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
    let behind = logs(&cluster, "n28731", &database).await;
    assert!(behind.len() < ahead.len(), "{behind:?} {ahead:?}");
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnection));
    cluster.hold_recheck(true);
    let claim = {
        let cluster = cluster.clone();
        let set = set.clone();
        tokio::spawn(async move { cluster.claim(&set, "next").await })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cluster.recheck_waiting() {
        assert!(
            Instant::now() < deadline,
            "the claim never reached its recheck"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let killed = Killed::search_1();
    cluster.disconnect("n28732").await;
    cluster.set_fault(&set, "n28731", None);
    cluster.hold_recheck(false);
    let next = claim
        .await
        .unwrap()
        .expect("claim after the reference died")
        .expect("lease");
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
    let lsn = next
        .write(
            &set,
            Body::new().upsert("row:9", serde_json::json!({ "n": 9 })),
            "t",
        )
        .await
        .unwrap();
    assert_eq!(
        lsn,
        *behind.last().unwrap() + 1,
        "the head stayed on the dead reference"
    );
    drop(next);
    drop(killed);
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
    // review L5: the refill writes each key page before it reads the next, so
    // it never holds more than one page (2 rows), not the shard's 5 items.
    assert!(
        cluster.refill_page_peak() <= 2,
        "a refill held {} items at once",
        cluster.refill_page_peak()
    );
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
/// on 1, so the write returns. The copy is `refused` and then repaired by
/// recover.md step 8 ("Shard refused"): refilled once from the commit set into
/// a second database, never snapshotted and never from :28731's log. The
/// refilled copy has the set's schema, not the assertion, holds the refused
/// row, is `in_sync`, and takes the next writes. :28731 is not rolled back.
#[tokio::test]
async fn refused_shard_copy_is_refilled() {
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
    let refills = cluster.refills();
    let snapshots = cluster.snapshots();

    let mut big = row_item(0, "k0");
    big.body = Body::new().upsert("row:0", serde_json::json!({ "n": 500 }));
    layout
        .write(Body::new(), vec![big])
        .await
        .expect("acked on :28731");
    until("n28732 refilled", || {
        let cluster = &cluster;
        let set = set.clone();
        let database = database.clone();
        async move {
            let in_sync = cluster
                .copies(&set)
                .await
                .map(|copies| {
                    copies
                        .iter()
                        .any(|c| c.node_id == "n28732" && c.state == "in_sync")
                })
                .unwrap_or(false);
            in_sync
                && cluster.live_database("n28732", &database).await != database
                && q(cluster, "n28732", &database, "SELECT VALUE n FROM row;")
                    .await
                    .contains("500")
        }
    })
    .await;
    assert_eq!(cluster.refills(), refills + 1, "refilled more than once");
    assert_eq!(
        cluster.snapshots(),
        snapshots,
        "a shard copy was snapshotted"
    );
    let schema = q(&cluster, "n28732", &database, "INFO FOR TABLE row;").await;
    assert!(
        !schema.contains("< 100"),
        "the assertion survived the refill: {schema}"
    );

    let ok = layout
        .write(Body::new(), vec![row_item(2, "k2")])
        .await
        .expect("writes continue");
    assert!(ok > 0);
    for node in ["n28731", "n28732"] {
        let database = database.clone();
        until(&format!("{node} has the next write"), || {
            let cluster = &cluster;
            let database = database.clone();
            async move {
                let rows = q(cluster, node, &database, "SELECT VALUE n FROM row;").await;
                rows.contains("500") && rows.contains('2') && rows.contains('4')
            }
        })
        .await;
    }
    until("health is green", || {
        let cluster = &cluster;
        let set = set.clone();
        async move { cluster.health(&set).await.ok() == Some(Health::Green) }
    })
    .await;
    assert_eq!(
        cluster.refills(),
        refills + 1,
        "a later write refilled again"
    );
    finish(&cluster, &scratch).await;
}

/// review H6: the next writer finds :28732's copy of shard 0 divergent (a
/// different fence at its tip), marks it `failed`, and refills it from the
/// commit set after the claim returns, off the shard apply lock. While that
/// refill waits before its switch, a new commit lands on :28731 only. The
/// refilled copy is aligned to the shard position read before its fill, so
/// it is behind that entry: it goes `lagging` and catches up from :28731's
/// log without another write. It is never `in_sync` with the commit missing.
#[tokio::test]
async fn a_commit_during_a_refill_reaches_the_refilled_copy() {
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
    for key in [0_i64, 2, 4] {
        layout
            .write(Body::new(), vec![row_item(key, &format!("k{key}"))])
            .await
            .unwrap();
    }
    until("both copies hold every entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let a = logs(cluster, "n28731", &database).await;
            a.len() >= 3 && a == logs(cluster, "n28732", &database).await
        }
    })
    .await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    // :28732 is one entry behind, and its tip has another fence: divergent.
    let tip = *logs(&cluster, "n28732", &database).await.last().unwrap();
    q(
        &cluster,
        "n28732",
        &database,
        &format!(
            "DELETE _repl_log:{tip}; UPDATE _repl_log:{} SET fence = 0; UPDATE _repl:state SET applied_lsn = {}, applied_fence = 0;",
            tip - 1,
            tip - 1
        ),
    )
    .await;
    let refills = cluster.refills();
    cluster.hold_switch(true);
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("claim");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cluster.switch_waiting() {
        assert!(
            Instant::now() < deadline,
            "the claim's refill never reached its switch"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut late = row_item(2, "k2");
    late.body = Body::new().upsert("row:2", serde_json::json!({ "n": 22 }));
    layout
        .write(Body::new(), vec![late])
        .await
        .expect("a commit during the refill");
    until(":28731 has the commit made during the refill", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            q(cluster, "n28731", &database, "SELECT VALUE n FROM row:2;")
                .await
                .contains("22")
        }
    })
    .await;
    cluster.hold_switch(false);
    until(
        ":28732 catches up the commit made during its refill",
        || {
            let cluster = &cluster;
            let set = set.clone();
            let database = database.clone();
            async move {
                let in_sync = cluster
                    .copies(&set)
                    .await
                    .map(|copies| {
                        copies
                            .iter()
                            .any(|c| c.node_id == "n28732" && c.state == "in_sync")
                    })
                    .unwrap_or(false);
                let a = logs(cluster, "n28731", &database).await;
                let b = logs(cluster, "n28732", &database).await;
                in_sync
                    && a.last() == b.last()
                    && q(cluster, "n28732", &database, "SELECT VALUE n FROM row:2;")
                        .await
                        .contains("22")
            }
        },
    )
    .await;
    assert_eq!(cluster.refills(), refills + 1, "refilled more than once");
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review M2: a previous writer left :28732's copy of shard 0 `failed`
/// because it was divergent, and stopped before the refill. The next writer
/// refills it from the commit set after the claim, and it ends `in_sync` with
/// every row.
#[tokio::test]
async fn an_inherited_divergent_shard_copy_is_refilled() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    for key in [0_i64, 2, 4] {
        layout
            .write(Body::new(), vec![row_item(key, &format!("k{key}"))])
            .await
            .unwrap();
    }
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    q(&cluster, "n28732", &database, "DELETE row;").await;
    cluster
        .mark_failed(&set, "n28732", "divergent")
        .await
        .unwrap();
    let refills = cluster.refills();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("claim");
    until(":28732 is refilled", || {
        let cluster = &cluster;
        let set = set.clone();
        let database = database.clone();
        async move {
            let in_sync = cluster
                .copies(&set)
                .await
                .map(|copies| {
                    copies.iter().any(|c| {
                        c.node_id == "n28732" && c.state == "in_sync" && c.reason.is_none()
                    })
                })
                .unwrap_or(false);
            let rows = q(cluster, "n28732", &database, "SELECT VALUE id FROM row;").await;
            in_sync
                && ["row:0", "row:2", "row:4"]
                    .iter()
                    .all(|id| rows.contains(id))
        }
    })
    .await;
    assert_eq!(cluster.refills(), refills + 1);
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Two rebuilds of one shard copy in one process take turns. The first holds
/// the copy's build lock from choosing its second database to its switch; the
/// previous database is removed one `map_reload` interval later (scale-audit
/// M14), and that removal takes the lock again. The second waits, then reads
/// the name the copy now serves and builds under the other name. Without the
/// lock both chose one name, and one's `REMOVE DATABASE` could wipe the
/// other's build. The interval is 500 ms here, so the removals are seen.
#[tokio::test]
async fn two_rebuilds_of_one_copy_take_turns() {
    let _guard = gate().await;
    let mut quick = config();
    quick.map_reload = Duration::from_millis(500);
    let cluster = Cluster::connect(&world().pg, quick).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    for key in [0_i64, 2, 4] {
        layout
            .write(Body::new(), vec![row_item(key, &format!("k{key}"))])
            .await
            .unwrap();
    }
    cluster.hold_switch(true);
    let first = layout.refill_copy_now(&set, "n28732");
    let second = async {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !cluster.switch_waiting() {
            assert!(
                Instant::now() < deadline,
                "the first refill never reached its switch"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        layout.refill_copy_now(&set, "n28732").await
    };
    let release = async {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !cluster.switch_waiting() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The second refill has had time to start its build.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            cluster.copy_builds_peak(&set, "n28732"),
            1,
            "two rebuilds of one copy ran at once"
        );
        cluster.hold_switch(false);
    };
    let (first, second, ()) = tokio::join!(first, second, release);
    first.expect("first refill");
    second.expect("second refill");
    assert_eq!(cluster.copy_builds_peak(&set, "n28732"), 1);
    let live = cluster.live_database("n28732", &database).await;
    assert!(
        live.ends_with('b'),
        "the second refill did not take the other name: {live}"
    );
    // Each refill's previous database goes one interval after its switch.
    until("the previous databases are dropped", || {
        let cluster = &cluster;
        let live = live.clone();
        let database = database.clone();
        async move {
            built_databases(cluster, "n28732", node_url("n28732"), NS, &database)
                .await
                .unwrap()
                == vec![live.clone()]
        }
    })
    .await;
    let names = built_databases(&cluster, "n28732", node_url("n28732"), NS, &database)
        .await
        .unwrap();
    assert_eq!(
        names,
        vec![live.clone()],
        "a previous database was left behind"
    );
    let rows = q(&cluster, "n28732", &database, "SELECT VALUE id FROM row;").await;
    for id in ["row:0", "row:2", "row:4"] {
        assert!(rows.contains(id), ":28732 lacks {id}: {rows}");
    }
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review L8: after a Postgres restore, a shard copy stores a higher fence
/// than the lease hands out. `Layout::open` raises its fence past it and
/// opens, instead of failing on that shard.
#[tokio::test]
async fn open_after_a_postgres_restore_raises_its_fence() {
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
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    let database = scratch.shards[0].database.clone();
    for node in ["n28731", "n28732"] {
        q(
            &cluster,
            node,
            &database,
            "UPDATE _repl:state SET fence = 40;",
        )
        .await;
    }
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("open after a restore");
    layout
        .write(Body::new(), vec![row_item(2, "b")])
        .await
        .expect("a write after the open");
    until("the shard takes the write under the raised fence", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let fence = q(
                cluster,
                "n28731",
                &database,
                "SELECT VALUE fence FROM ONLY _repl:state;",
            )
            .await;
            fence
                .trim()
                .trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<i64>()
                .is_ok_and(|fence| fence > 40)
        }
    })
    .await;
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review M3: every copy of the wiki's search shards is silent when the
/// next writer opens the layout. `Layout::open` does not wait for them: it
/// returns after `down`, commits ack on the commit set, and the shard applies
/// wait in the queue. Once the search pool answers, the shards take them.
#[tokio::test]
async fn open_while_the_search_pool_is_down() {
    let _guard = gate().await;
    let mut quick = config();
    quick.down = Duration::from_secs(1);
    quick.probe = Duration::from_millis(200);
    let cluster = Cluster::connect(&world().pg, quick).await.expect("cluster");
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
        .unwrap();
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    for node in ["n28731", "n28732"] {
        cluster
            .hold_state(node, node_url(node), true)
            .await
            .unwrap();
    }
    let layout = tokio::time::timeout(
        Duration::from_secs(20),
        Layout::open(cluster.clone(), &scratch.db_id, "next", None),
    )
    .await
    .expect("open must not wait for a silent search pool")
    .expect("open");
    let mut next = row_item(2, "b");
    next.body = Body::new().upsert("row:2", serde_json::json!({ "n": 22 }));
    layout
        .write(Body::new(), vec![next])
        .await
        .expect("the commit acks while the search pool is silent");
    for node in ["n28731", "n28732"] {
        cluster
            .hold_state(node, node_url(node), false)
            .await
            .unwrap();
    }
    let database = scratch.shards[0].database.clone();
    until("both shard copies take the queued commit", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let mut all = true;
            for node in ["n28731", "n28732"] {
                all &= q(cluster, node, &database, "SELECT VALUE n FROM row:2;")
                    .await
                    .contains("22");
            }
            all
        }
    })
    .await;
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H7 / D6: every copy of the commit set is wiped, so its history
/// restarts from lsn 0 while the shards' cursors still name the old commits.
/// The next open moves the shards to a new epoch: new, empty shard sets on
/// the same nodes, and the old epoch's sets and databases are removed. The
/// old rows (which the rebuilt history may have deleted) are not searchable,
/// a token from before reads as `behind`, and new commits fill the new epoch.
#[tokio::test]
async fn a_restarted_commit_set_moves_the_shards_to_a_new_epoch() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let mut last = 0;
    for key in 0..4_i64 {
        last = layout
            .write(Body::new(), vec![row_item(key, &format!("k{key}"))])
            .await
            .unwrap();
    }
    let before = layout.read("SELECT * FROM row", None).await.unwrap();
    assert!(before.rows.contains("row:3"), "{before:?}");
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    remove_database(&cluster, "g8000", node_url("g8000"), NS, &scratch.commit_db)
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("open after the commit set restarted");
    for (index, shard) in scratch.shards.iter().enumerate() {
        let next = shard_set_id(&scratch.db_id, 2, index as i32);
        assert_eq!(
            cluster.copies(&next).await.unwrap().len(),
            2,
            "{next} has no copies"
        );
        assert!(
            cluster.copies(&shard.set_id).await.unwrap().is_empty(),
            "the old epoch's {} stayed",
            shard.set_id
        );
        for node in &shard.nodes {
            let old = raw(
                &cluster,
                node,
                node_url(node),
                NS,
                &shard.database,
                "SELECT * FROM row;",
            )
            .await
            .unwrap_or_default();
            assert!(
                !old.contains("row:"),
                "{node} kept {}: {old}",
                shard.database
            );
        }
    }
    let after = layout.read("SELECT * FROM row", None).await.unwrap();
    assert!(
        !after.rows.contains("row:"),
        "old rows are still searchable: {after:?}"
    );
    let stale = layout.read("SELECT * FROM row", Some(last)).await.unwrap();
    assert!(
        stale.partial.iter().any(|p| p.reason == "behind"),
        "a token from before the restart passed: {stale:?}"
    );
    layout
        .write(Body::new(), vec![row_item(9, "fresh")])
        .await
        .unwrap();
    until("the new epoch takes the new commit", || {
        let layout = &layout;
        async move {
            layout
                .read("SELECT * FROM row", None)
                .await
                .is_ok_and(|read| read.rows.contains("row:9"))
        }
    })
    .await;
    for shard in &scratch.shards {
        for node in &shard.nodes {
            let _ = remove_database(
                &cluster,
                node,
                node_url(node),
                NS,
                &format!("{}__e2", shard.database),
            )
            .await;
        }
    }
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Releases `Layout::hold_queue_rebuild` when dropped, so a failed assertion
/// does not leave every later open of the suite waiting on it.
struct RebuildHold;

impl Drop for RebuildHold {
    fn drop(&mut self) {
        Layout::hold_queue_rebuild(false);
    }
}

/// scale-audit L6: an epoch flip opens the new epoch's copies `joining`, and
/// they are `in_sync` once the open's queue rebuild is done. Held before it,
/// their databases exist and hold no row: they are no read candidate and the
/// router answers `behind`. Before the fix they read `in_sync` from the flip
/// on, and a read of the new epoch returned no row from them with nothing to
/// say so. After the open they are live targets: a commit lands on them and a
/// read of the new epoch returns it.
#[tokio::test]
async fn a_flipped_epoch_opens_its_copies_joining_until_the_queue_rebuild_is_done() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    for key in 0..4_i64 {
        layout
            .write(Body::new(), vec![row_item(key, &format!("k{key}"))])
            .await
            .unwrap();
    }
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    remove_database(&cluster, "g8000", node_url("g8000"), NS, &scratch.commit_db)
        .await
        .unwrap();
    Layout::hold_queue_rebuild(true);
    let _release = RebuildHold;
    let mut flipped = Vec::new();
    let (opened, ()) = tokio::join!(
        Layout::open(cluster.clone(), &scratch.db_id, "next", None),
        async {
            until("the open stops before its queue rebuild", || async {
                Layout::queue_rebuild_waiting()
            })
            .await;
            let router = surrealastic::Router::start(cluster.clone()).await.unwrap();
            for (index, shard) in scratch.shards.iter().enumerate() {
                let next = shard_set_id(&scratch.db_id, 2, index as i32);
                flipped.push(next.clone());
                let copies = cluster.copies(&next).await.unwrap();
                assert_eq!(copies.len(), 2, "{next} has no copies");
                for copy in &copies {
                    assert_eq!(
                        copy.state, "joining",
                        "{next} on {} reads {} before anything was replayed",
                        copy.node_id, copy.state
                    );
                    assert_eq!(
                        copy.database,
                        format!("{}__e2", shard.database),
                        "{next} on {} does not name the new epoch's database",
                        copy.node_id
                    );
                    let rows = raw(
                        &cluster,
                        &copy.node_id,
                        node_url(&copy.node_id),
                        NS,
                        &copy.database,
                        "SELECT * FROM row;",
                    )
                    .await
                    .unwrap();
                    assert!(
                        !rows.contains("row:"),
                        "{next} on {} holds rows before the replay: {rows}",
                        copy.node_id
                    );
                }
                let candidates = router.candidate_nodes(&next).await;
                assert!(
                    candidates.is_empty(),
                    "{next}: empty copies are read candidates: {candidates:?}"
                );
                let read = router
                    .read_set(
                        &next,
                        "SELECT * FROM row",
                        None,
                        None,
                        Duration::from_secs(2),
                    )
                    .await;
                assert_eq!(
                    read,
                    Err("behind".to_string()),
                    "{next}: a read of the new epoch answered from empty copies"
                );
            }
            Layout::hold_queue_rebuild(false);
        }
    );
    let layout = opened.expect("open after the flip");
    let router = surrealastic::Router::start(cluster.clone()).await.unwrap();
    for next in &flipped {
        let states: Vec<String> = cluster
            .copies(next)
            .await
            .unwrap()
            .into_iter()
            .map(|copy| copy.state)
            .collect();
        assert_eq!(states, vec!["in_sync", "in_sync"], "{next} after the open");
        assert_eq!(
            router.candidate_nodes(next).await.len(),
            2,
            "{next}: the in_sync copies are no read candidates"
        );
    }
    let after = layout.read("SELECT * FROM row", None).await.unwrap();
    assert!(
        !after.rows.contains("row:") && after.partial.is_empty(),
        "the new epoch is not open empty: {after:?}"
    );
    layout
        .write(Body::new(), vec![row_item(9, "fresh")])
        .await
        .unwrap();
    until("the new epoch takes the new commit", || {
        let layout = &layout;
        async move {
            layout
                .read("SELECT * FROM row", None)
                .await
                .is_ok_and(|read| read.rows.contains("row:9"))
        }
    })
    .await;
    for shard in &scratch.shards {
        for node in &shard.nodes {
            let _ = remove_database(
                &cluster,
                node,
                node_url(node),
                NS,
                &format!("{}__e2", shard.database),
            )
            .await;
        }
    }
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// A read with `min_commit` past every copy's cursor is `behind`, though
/// every copy is in sync and answers. The check used to be swallowed:
/// `Layout::read` skipped the statement that threw, and both scripts read the
/// cursor with `FROM ONLY`, so it reported nothing on a shard without one.
#[tokio::test]
async fn a_fresh_read_past_the_cursor_is_behind() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let last = layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    let database = scratch.shards[0].database.clone();
    let last_s = last.to_string();
    until("both copies of shard 0 hold the cursor", || {
        let cluster = &cluster;
        let database = database.clone();
        let last_s = last_s.clone();
        async move {
            let mut all = true;
            for node in ["n28731", "n28732"] {
                all &= q(
                    cluster,
                    node,
                    &database,
                    "SELECT VALUE commit FROM _layout:cursor;",
                )
                .await
                .contains(&last_s);
            }
            all
        }
    })
    .await;
    let fresh = layout.read("SELECT * FROM row", Some(last)).await.unwrap();
    assert!(fresh.partial.is_empty(), "{fresh:?}");
    let ahead = layout
        .read("SELECT * FROM row", Some(last + 10))
        .await
        .unwrap();
    assert!(
        ahead
            .partial
            .iter()
            .any(|p| p.shard == 0 && p.reason == "behind"),
        "a read past the cursor passed: {ahead:?}"
    );
    let router = surrealastic::Router::start(cluster.clone()).await.unwrap();
    let set = scratch.shards[0].set_id.clone();
    let routed = router
        .read_set(
            &set,
            "SELECT * FROM row",
            Some(last + 10),
            None,
            Duration::from_secs(2),
        )
        .await;
    assert_eq!(
        routed,
        Err("behind".to_string()),
        "the router passed a read past the cursor"
    );
    let routed = router
        .read_set(
            &set,
            "SELECT * FROM row",
            Some(last),
            None,
            Duration::from_secs(2),
        )
        .await
        .map(|value| value.to_string());
    assert!(routed.is_ok_and(|rows| rows.contains("row:0")));
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Graph commit sets trimmed, as step 14 will run them.
fn trimming() -> Config {
    let mut config = config();
    config.retain_log = true;
    config.trim_graph = true;
    config
}

/// Every shard copy drops its sends, so the shard applies of the next commits
/// wait in the queue.
fn search_down(cluster: &Cluster, scratch: &Scratch, down: bool) {
    for shard in &scratch.shards {
        for node in &shard.nodes {
            cluster.set_fault(&shard.set_id, node, down.then_some(Fault::DropConnection));
        }
    }
}

/// Commit lsns `_layout_commit` still holds on the commit set.
async fn queue_rows(cluster: &Cluster, scratch: &Scratch) -> String {
    q(
        cluster,
        "g8000",
        &scratch.commit_db,
        "SELECT VALUE id FROM _layout_commit;",
    )
    .await
}

/// Both copies of every shard hold `row:{key}`.
async fn until_rows(cluster: &Cluster, scratch: &Scratch, keys: &[i64]) {
    for shard in &scratch.shards {
        for node in &shard.nodes {
            let database = shard.database.clone();
            let label = format!("{node} {} has rows {keys:?}", shard.set_id);
            until(&label, || {
                let cluster = cluster;
                let database = database.clone();
                async move {
                    let rows = q(cluster, node, &database, "SELECT VALUE id FROM row;").await;
                    keys.iter()
                        .filter(|key| *key % 2 == i64::from(database.ends_with('1')))
                        .all(|key| rows.contains(&format!("row:{key}")))
                }
            })
            .await;
        }
    }
}

/// review H4 / D4: the search pool misses three commits, and commit-set
/// retention runs meanwhile. `_layout_commit` is the shards' queue, so it
/// keeps every commit after the lowest shard cursor, though the graph copy
/// has applied them all. When the search pool answers again, the shards
/// replay the queue: nothing is refilled.
#[tokio::test]
async fn a_short_search_outage_keeps_the_queue() {
    let _guard = gate().await;
    let cluster = Cluster::connect(&world().pg, trimming())
        .await
        .expect("cluster");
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
        .unwrap();
    search_down(&cluster, &scratch, true);
    let mut missed = Vec::new();
    for key in 1..=3_i64 {
        missed.push(
            layout
                .write(Body::new(), vec![row_item(key, "b")])
                .await
                .unwrap(),
        );
    }
    layout.retain().await.unwrap();
    let rows = queue_rows(&cluster, &scratch).await;
    for commit in &missed {
        assert!(
            rows.contains(&format!("_layout_commit:{commit}")),
            "retention deleted commit {commit} the shards still need: {rows}"
        );
    }
    let refills = cluster.refills();
    search_down(&cluster, &scratch, false);
    until_rows(&cluster, &scratch, &[0, 1, 2, 3]).await;
    assert_eq!(
        cluster.refills(),
        refills,
        "a short outage refilled a shard"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H4 / D4: the same outage with `REPL_LOG_RETAIN` of 1. The limit
/// passes the shards' cursor, so those queue rows go, and the shards are
/// refilled from the item table: they still end with every row.
#[tokio::test]
async fn a_shard_past_the_retain_limit_is_refilled() {
    let _guard = gate().await;
    let mut short = trimming();
    short.log_retain_entries = 1;
    short.probe = Duration::from_millis(200);
    let cluster = Cluster::connect(&world().pg, short).await.expect("cluster");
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
        .unwrap();
    search_down(&cluster, &scratch, true);
    let mut missed = Vec::new();
    for key in 1..=3_i64 {
        missed.push(
            layout
                .write(Body::new(), vec![row_item(key, "b")])
                .await
                .unwrap(),
        );
    }
    layout.retain().await.unwrap();
    let rows = queue_rows(&cluster, &scratch).await;
    assert!(
        !rows.contains(&format!("_layout_commit:{}", missed[0])),
        "the limit did not trim the queue: {rows}"
    );
    let refills = cluster.refills();
    search_down(&cluster, &scratch, false);
    until_rows(&cluster, &scratch, &[0, 1, 2, 3]).await;
    assert!(
        cluster.refills() > refills,
        "a shard past the limit was not refilled"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H4: the writer restarts during a search outage. The claim of the
/// commit set runs retention before the layout knows any shard cursor, so it
/// trims `_layout_commit` only by the limits, and the next writer replays the
/// queue instead of refilling every shard.
#[tokio::test]
async fn a_writer_restart_during_a_search_outage_replays_the_queue() {
    let _guard = gate().await;
    let cluster = Cluster::connect(&world().pg, trimming())
        .await
        .expect("cluster");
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
        .unwrap();
    search_down(&cluster, &scratch, true);
    let mut missed = Vec::new();
    for key in 1..=3_i64 {
        missed.push(
            layout
                .write(Body::new(), vec![row_item(key, "b")])
                .await
                .unwrap(),
        );
    }
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    search_down(&cluster, &scratch, false);
    let refills = cluster.refills();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("reopen");
    let rows = queue_rows(&cluster, &scratch).await;
    for commit in &missed {
        assert!(
            rows.contains(&format!("_layout_commit:{commit}")),
            "the claim's retention deleted commit {commit}: {rows}"
        );
    }
    until_rows(&cluster, &scratch, &[0, 1, 2, 3]).await;
    assert_eq!(
        cluster.refills(),
        refills,
        "a writer restart refilled a shard"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// scale-audit M10: the writer restarts during a search outage, and the
/// commit set's copy misses its state read at open (a busy socket gate).
/// `Layout::open` waits for a copy as long as `wait_through` does, and returns
/// `Ok` with the queue rebuilt once it answers. Before: one 400 ms pass, then
/// `Err`, and `serve` exited — a slow search copy took the writer down.
#[tokio::test]
async fn a_slow_commit_copy_does_not_fail_the_open() {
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
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    search_down(&cluster, &scratch, true);
    for key in 1..=3_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "b")])
            .await
            .unwrap();
    }
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    Layout::hold_commit_source("g8000", true);
    let holds = Layout::commit_source_holds();
    let refills = cluster.refills();
    let (opened, ()) = tokio::join!(
        Layout::open(cluster.clone(), &scratch.db_id, "next", None),
        async {
            // The claim is done and the open is asking the commit copy.
            until("the open asks the commit copy", || async {
                Layout::commit_source_holds() > holds
            })
            .await;
            Layout::hold_commit_source("g8000", false);
        }
    );
    let layout = opened.expect("Layout::open returns Ok once the copy answers");
    let lag = layout.cached_lag().await;
    assert_eq!(
        lag.len(),
        scratch.shards.len(),
        "every shard's cursor is known: the queue was rebuilt at open, {lag:?}"
    );
    search_down(&cluster, &scratch, false);
    until_rows(&cluster, &scratch, &[0, 1, 2, 3]).await;
    assert_eq!(
        cluster.refills(),
        refills,
        "a slow commit copy refilled a shard"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// scale-audit M10: the commit set's copy does not answer for longer than the
/// open waits. The open returns `Ok` with no queue — lag reads unknown, as it
/// does while a shard copy is down — and the pump rebuilds the queue, with a
/// back-off, once the copy answers: the writer was up all along. Before:
/// `Err`, and the writer was down for as long as the copy was slow.
#[tokio::test]
async fn a_silent_commit_copy_leaves_the_queue_for_the_pump() {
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
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    search_down(&cluster, &scratch, true);
    for key in 1..=3_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "b")])
            .await
            .unwrap();
    }
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    Layout::hold_commit_source("g8000", true);
    let started = Instant::now();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("the open goes on without the commit copy");
    assert!(
        started.elapsed() >= Duration::from_secs(9),
        "the open waited `wait_through`'s 10 s first: {:?}",
        started.elapsed()
    );
    assert!(
        layout.cached_lag().await.is_empty(),
        "a shard cursor is known while the queue is unbuilt"
    );
    Layout::hold_commit_source("g8000", false);
    let refills = cluster.refills();
    until("the pump rebuilds the queue", || {
        let layout = &layout;
        let shards = scratch.shards.len();
        async move { layout.cached_lag().await.len() == shards }
    })
    .await;
    search_down(&cluster, &scratch, false);
    until_rows(&cluster, &scratch, &[0, 1, 2, 3]).await;
    assert_eq!(
        cluster.refills(),
        refills,
        "the queue was rebuilt, not a refill"
    );
    let lag = layout.cached_lag().await;
    assert_eq!(lag.len(), scratch.shards.len(), "{lag:?}");
    assert!(
        lag.iter().all(|shard| shard.behind == 0),
        "a shard is still behind: {lag:?}"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review L1 / D13: :28732's copy of a shard is only behind, and :28731's
/// shard log no longer reaches it (`REPL_LOG_RETAIN` of 2). It is snapshotted
/// from :28731, its other copy, which holds the same projection: one export
/// and import, not a refill from the commit set. A divergent shard copy is
/// still refilled (`refilled_shard_is_caught_up`, `shard_divergent`).
#[tokio::test]
async fn a_behind_shard_copy_past_the_log_is_snapshotted() {
    let _guard = gate().await;
    let mut short = config();
    short.retain_log = true;
    short.log_retain_entries = 2;
    let cluster = Cluster::connect(&world().pg, short).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    for key in 0..2_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "a")])
            .await
            .unwrap();
    }
    until("both copies hold the first entries", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            let a = logs(cluster, "n28731", &database).await;
            !a.is_empty() && a.last() == logs(cluster, "n28732", &database).await.last()
        }
    })
    .await;
    cluster.set_fault(&set, "n28732", Some(Fault::DropConnection));
    for key in 2..8_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "b")])
            .await
            .unwrap();
    }
    layout.retain_set(&set).await.unwrap();
    let behind = logs(&cluster, "n28732", &database).await;
    let kept = logs(&cluster, "n28731", &database).await;
    assert!(
        kept.first().copied().unwrap_or(0) > behind.last().copied().unwrap_or(0) + 1,
        ":28731's log still reaches :28732: {kept:?} vs {behind:?}"
    );
    cluster.set_fault(&set, "n28732", None);
    let (snapshots, refills) = (cluster.snapshots(), cluster.refills());
    layout.catch_up(&set).await.expect("catch up :28732");
    until(":28732 is back in sync", || {
        let cluster = &cluster;
        let set = set.clone();
        async move {
            cluster
                .copies(&set)
                .await
                .map(|copies| {
                    copies
                        .iter()
                        .any(|c| c.node_id == "n28732" && c.state == "in_sync")
                })
                .unwrap_or(false)
        }
    })
    .await;
    assert_eq!(
        cluster.snapshots(),
        snapshots + 1,
        "not snapshotted from its other copy"
    );
    assert_eq!(
        cluster.refills(),
        refills,
        "a behind shard copy was refilled"
    );
    let rows_a = q(
        &cluster,
        "n28731",
        &database,
        "SELECT VALUE id FROM row ORDER BY id;",
    )
    .await;
    let rows_b = q(
        &cluster,
        "n28732",
        &database,
        "SELECT VALUE id FROM row ORDER BY id;",
    )
    .await;
    assert_eq!(rows_a, rows_b);
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review L7: with graph trimming on, every probe tick reads the shard
/// cursors. :28731 answers those reads slower than the 400 ms bound. The read
/// is cancelled on its own maintenance connection: the socket that carries
/// :28731's live writes is not dropped and redialed, and writes go on.
#[tokio::test]
async fn a_slow_maintenance_read_keeps_the_write_socket() {
    let _guard = gate().await;
    let mut quiet = trimming();
    quiet.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    for key in 0..3_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "a")])
            .await
            .unwrap();
    }
    layout.retain().await.unwrap();
    let dials = cluster.dials();
    let maint = cluster.maint_dials();
    cluster.slow_maintenance("n28731", Some(Duration::from_millis(600)));
    layout.probe_now().await;
    layout.probe_now().await;
    assert_eq!(
        cluster.dials(),
        dials,
        "a slow maintenance read dropped the socket live writes use"
    );
    assert!(
        cluster.maint_dials() > maint,
        "the probe did not read the cursors on the maintenance connection"
    );
    cluster.slow_maintenance("n28731", None);
    layout
        .write(Body::new(), vec![row_item(4, "b")])
        .await
        .expect("a write after the slow reads");
    until_rows(&cluster, &scratch, &[0, 1, 2, 4]).await;
    assert_eq!(cluster.dials(), dials, "the write redialed :28731");
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// The shard copy on `node` holds a cursor and a stray row from a commit the
/// commit set does not hold.
async fn stale_cursor(cluster: &Cluster, node: &str, database: &str, commit: i64, fence: i64) {
    q(
        cluster,
        node,
        database,
        &format!(
            "UPSERT _layout:cursor SET commit = {commit}, fence = {fence}; UPSERT row:77 CONTENT {{ n: 77 }};"
        ),
    )
    .await;
}

/// review H5 / D5: :28732's copy of shard 0 says it applied commit 99, which
/// the commit set does not hold (a tip the claim discarded), and holds a row
/// from it. The next open refills that copy from the commit set: the row is
/// gone, the cursor is the head, and the other copy is untouched.
#[tokio::test]
async fn a_cursor_past_the_head_is_refilled() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let database = scratch.shards[0].database.clone();
    let mut head = 0;
    for key in 0..3_i64 {
        head = layout
            .write(Body::new(), vec![row_item(key, "a")])
            .await
            .unwrap();
    }
    until_rows(&cluster, &scratch, &[0, 1, 2]).await;
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    stale_cursor(&cluster, "n28732", &database, 99, 1).await;
    let refills = cluster.refills();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("open");
    assert_eq!(
        cluster.refills(),
        refills + 1,
        "the copy past the head was not refilled"
    );
    let rows = q(&cluster, "n28732", &database, "SELECT VALUE id FROM row;").await;
    assert!(
        !rows.contains("row:77"),
        "the discarded commit's row stayed: {rows}"
    );
    let cursor = q(
        &cluster,
        "n28732",
        &database,
        "SELECT VALUE commit FROM _layout:cursor;",
    )
    .await;
    assert!(
        cursor.contains(&head.to_string()),
        "cursor {cursor}, head {head}"
    );
    until_rows(&cluster, &scratch, &[0, 1, 2]).await;
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H5 / D5: the cursor names the head's lsn under another fence: a
/// commit a later writer reissued at that lsn. Compared by lsn alone it would
/// pass; by `(commit, fence)` it is refilled.
#[tokio::test]
async fn a_cursor_with_another_fence_is_refilled() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let database = scratch.shards[0].database.clone();
    let mut head = 0;
    for key in 0..3_i64 {
        head = layout
            .write(Body::new(), vec![row_item(key, "a")])
            .await
            .unwrap();
    }
    until_rows(&cluster, &scratch, &[0, 1, 2]).await;
    // Every cursor names the commit's fence, as `_layout_commit` holds it.
    let held = q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        &format!("SELECT VALUE fence FROM _layout_commit:{head};"),
    )
    .await;
    let named = q(
        &cluster,
        "n28731",
        &database,
        "SELECT VALUE fence FROM _layout:cursor;",
    )
    .await;
    assert_eq!(
        named.trim(),
        held.trim(),
        "the cursor does not name the commit's fence"
    );
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    stale_cursor(&cluster, "n28732", &database, head, 999).await;
    let refills = cluster.refills();
    let layout = Layout::open(cluster.clone(), &scratch.db_id, "next", None)
        .await
        .expect("open");
    assert_eq!(
        cluster.refills(),
        refills + 1,
        "a reissued commit passed as the same one"
    );
    let rows = q(&cluster, "n28732", &database, "SELECT VALUE id FROM row;").await;
    assert!(
        !rows.contains("row:77"),
        "the discarded commit's row stayed: {rows}"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H5: the commit set has two copies, and :28731's (first in node
/// order) is still `in_sync` but behind: its sends are held. A refill reads
/// `L0`, the items, and the tail from one copy at the writer's head, :28732,
/// so the refilled shard copy has every commit. Before, it took `L0` from the
/// highest copy and the items and tail from the first in-sync one, and lost
/// the commits in between.
#[tokio::test]
async fn a_refill_reads_one_commit_copy_at_the_head() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch_with(
        &cluster,
        &["n28731", "n28732"],
        &[vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let commit_set = format!("{}:commit", scratch.db_id);
    let set = scratch.shards[0].set_id.clone();
    let database = scratch.shards[0].database.clone();
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    until_rows(&cluster, &scratch, &[0]).await;
    cluster.set_fault(&commit_set, "n28731", Some(Fault::HoldSend));
    for key in 1..4_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "b")])
            .await
            .unwrap();
    }
    until_rows(&cluster, &scratch, &[0, 1, 2, 3]).await;
    layout
        .refill_copy_now(&set, "n28732")
        .await
        .expect("refill");
    let rows = q(&cluster, "n28732", &database, "SELECT VALUE id FROM row;").await;
    for key in 0..4 {
        assert!(
            rows.contains(&format!("row:{key}")),
            "the refill lost row:{key}: {rows}"
        );
    }
    cluster.set_fault(&commit_set, "n28731", None);
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review M11: a replay of the commit set onto shard copies skips a copy that
/// is `failed`; its repair owns its rows. Both shard copies miss a commit,
/// :28732 is `failed` when the next writer opens the layout, and the replay
/// after the cursor reaches :28731 only.
#[tokio::test]
async fn replay_skips_a_failed_copy() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["g8000"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let database = scratch.shards[1].database.clone();
    let set = scratch.shards[1].set_id.clone();
    layout
        .write(Body::new(), vec![row_item(1, "first")])
        .await
        .unwrap();
    until("both copies hold row:1", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            q(cluster, "n28731", &database, "SELECT * FROM row:1;")
                .await
                .contains("row:1")
                && q(cluster, "n28732", &database, "SELECT * FROM row:1;")
                    .await
                    .contains("row:1")
        }
    })
    .await;
    // Both shard copies drop the send, so the commit is only queued. (A
    // paused node would take the old writer's in-flight send on unpause.)
    cluster.set_fault(&set, "n28731", Some(Fault::DropConnection));
    cluster.set_fault(&set, "n28732", Some(Fault::DropConnection));
    let mut next = row_item(1, "first");
    next.body = Body::new().upsert("row:1", serde_json::json!({ "n": 77 }));
    layout.write(Body::new(), vec![next]).await.unwrap();
    let db_id = scratch.db_id.clone();
    drop(layout);
    cluster.set_fault(&set, "n28731", None);
    cluster.set_fault(&set, "n28732", None);
    for node in ["n28731", "n28732"] {
        let n = q(&cluster, node, &database, "SELECT VALUE n FROM row:1;").await;
        assert!(
            !n.contains("77"),
            "{node} took the commit before the replay: {n}"
        );
    }
    cluster.upsert_copy(&set, "n28732", "failed").await.unwrap();
    let layout = Layout::open(cluster.clone(), &db_id, "holder", None)
        .await
        .expect("reopen");
    until(":28731 takes the replayed commit", || {
        let cluster = &cluster;
        let database = database.clone();
        async move {
            q(cluster, "n28731", &database, "SELECT VALUE n FROM row:1;")
                .await
                .contains("77")
        }
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let failed = q(&cluster, "n28732", &database, "SELECT VALUE n FROM row:1;").await;
    assert!(
        !failed.contains("77"),
        "a failed copy took the replay: {failed}"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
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
    // A probe tick during the pause would mark the copies down, and a shard
    // read after it answers `behind` instead of timing out.
    short.probe = Duration::from_secs(3600);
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
        // The refill holds shard 0's apply lock (H6). The write queues its
        // commit for that shard instead of waiting for the refill.
        let started = Instant::now();
        let commit = layout
            .write(Body::new(), vec![item])
            .await
            .expect("late commit");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the write waited for the refill: {:?}",
            started.elapsed()
        );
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

/// scale-audit H3: one `_layout_item.body` on the commit set that is not a
/// logged body (a hand edit, a corrupt restore) stops the refill of a shard that
/// lost its copies, naming the key. The shard is not rebuilt without the
/// document: no copy is switched in and no second database is left behind.
#[tokio::test]
async fn a_malformed_item_body_fails_the_refill() {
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
        .write(Body::new(), vec![row_item(0, "even"), row_item(1, "odd")])
        .await
        .unwrap();
    let database = scratch.shards[0].database.clone();
    // The field is typed `object`: the mangled body is an object that is not
    // a logged body.
    q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        "UPDATE _layout_item:0 SET body = { statements: \"garbage\", params: {} };",
    )
    .await;
    for node in ["n28731", "n28732"] {
        remove_database(&cluster, node, node_url(node), NS, &database)
            .await
            .unwrap();
    }
    let err = layout
        .refill(0)
        .await
        .expect_err("a mangled item body must fail the refill, not skip the document");
    let text = format!("{err:#}");
    assert!(text.contains("_layout_item:0"), "{text}");
    for node in ["n28731", "n28732"] {
        assert_eq!(
            cluster.live_database(node, &database).await,
            database,
            "{node} was switched to a database built without the document"
        );
        let left = built_databases(&cluster, node, node_url(node), NS, &database)
            .await
            .unwrap_or_default();
        assert!(left.is_empty(), "{node} kept a built database: {left:?}");
    }
    finish(&cluster, &scratch).await;
}

/// scale-audit H3, M10: one `_layout_commit.items[]` entry that is not an item
/// fails that shard's queue rebuild, naming the commit, instead of queueing a
/// commit that writes no document. The shard lost its copies, so the open reads
/// the queue from the first commit. The open goes on (M10): the shard waits
/// for the pump's retry with that error, and the retry fails on it again.
#[tokio::test]
async fn a_malformed_commit_item_fails_the_queue_rebuild() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["g8000"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let commit = layout
        .write(Body::new(), vec![row_item(1, "b")])
        .await
        .unwrap();
    let database = scratch.shards[1].database.clone();
    let db_id = scratch.db_id.clone();
    drop(layout);
    cluster
        .expire_lease(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap();
    q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        &format!("UPDATE _layout_commit:{commit} SET items = [\"garbage\"];"),
    )
    .await;
    for node in ["n28731", "n28732"] {
        remove_database(&cluster, node, node_url(node), NS, &database)
            .await
            .unwrap();
    }
    let layout = Layout::open(cluster.clone(), &db_id, "next", None)
        .await
        .expect("the open goes on; the shard waits (M10)");
    let waiting = layout.rebuild_waiting().await;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(
        waiting[0].0, 1,
        "only the shard that reads the entry: {waiting:?}"
    );
    assert!(
        waiting[0].1.contains(&format!("_layout_commit:{commit}")),
        "{}",
        waiting[0].1
    );
    // The pump retries with a back-off; the entry does not parse, so it fails
    // again and the shard keeps waiting, nothing queued.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let waiting = layout.rebuild_waiting().await;
    assert_eq!(waiting.len(), 1, "the retry dropped the shard: {waiting:?}");
    assert!(
        waiting[0].1.contains(&format!("_layout_commit:{commit}")),
        "{}",
        waiting[0].1
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H3 / D3: a whole-shard refill builds every copy in its second
/// database. Until the switch, Postgres and readers keep the live databases,
/// which are never filled in place. The switch moves both copies together, and
/// the previous databases are removed.
#[tokio::test]
async fn refill_switches_every_copy_together() {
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
    let database = scratch.shards[0].database.clone();
    for node in ["n28731", "n28732"] {
        remove_database(&cluster, node, node_url(node), NS, &database)
            .await
            .unwrap();
    }
    layout.hold_switch(true);
    let refill = layout.refill(0);
    let held = async {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !layout.switch_waiting() {
            assert!(Instant::now() < deadline, "refill never reached its switch");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for node in ["n28731", "n28732"] {
            assert_eq!(
                cluster.live_database(node, &database).await,
                database,
                "{node} switched before every copy was built"
            );
            let live = raw(
                &cluster,
                node,
                node_url(node),
                NS,
                &database,
                "SELECT * FROM row;",
            )
            .await
            .unwrap();
            assert!(
                !live.contains("k0"),
                "{node} live database was filled in place: {live}"
            );
            let built = built_databases(&cluster, node, node_url(node), NS, &database)
                .await
                .unwrap()
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{node} has no second database"));
            assert!(
                built.starts_with(&format!("{database}__{node}__f")),
                "{node} built {built}: the name carries no fence"
            );
            let side = raw(
                &cluster,
                node,
                node_url(node),
                NS,
                &built,
                "SELECT * FROM row;",
            )
            .await
            .unwrap();
            assert!(
                side.contains("row:0"),
                "{node} second database is not filled: {side}"
            );
        }
        layout.hold_switch(false);
    };
    let (filled, ()) = tokio::join!(refill, held);
    filled.expect("refill");
    for node in ["n28731", "n28732"] {
        let live = cluster.live_database(node, &database).await;
        assert!(
            live.starts_with(&format!("{database}__{node}__f")),
            "{node} serves {live}"
        );
        let rows = q(&cluster, node, &database, "SELECT * FROM row;").await;
        assert!(rows.contains("row:0"), "{node} {rows}");
        let cursor = q(
            &cluster,
            node,
            &database,
            "SELECT VALUE commit FROM _layout:cursor;",
        )
        .await;
        assert!(
            !cursor.trim_matches(|c| c == '[' || c == ']').is_empty(),
            "{node} cursor {cursor}"
        );
        let gone = raw(
            &cluster,
            node,
            node_url(node),
            NS,
            &database,
            "INFO FOR DB;",
        )
        .await;
        assert!(
            gone.is_err() || !gone.as_deref().unwrap_or("").contains("row"),
            "{node} previous database stayed: {gone:?}"
        );
    }
    let read = layout.read("SELECT * FROM row;", None).await.expect("read");
    assert!(read.rows.contains("row:0"), "{read:?}");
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

/// Step 11 review, issue 1: maintenance reads on :28731 are slow (each one
/// outlives its bound), as during a long refill. The monitor reads
/// `_repl:state` on a socket of its own, so its probes keep answering and
/// :28731 stays `up`.
#[tokio::test]
async fn the_monitor_probe_keeps_its_own_socket() {
    let _guard = gate().await;
    let mut fast = config();
    fast.probe = Duration::from_millis(200);
    fast.down = Duration::from_secs(3);
    fast.lease = Duration::from_secs(10);
    fast.renew = Duration::from_secs(3);
    let cluster = Cluster::connect(&world().pg, fast).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    cluster.slow_maintenance("n28731", Some(Duration::from_secs(2)));
    let monitor = Monitor::start(cluster.clone(), "monitor-own-socket")
        .await
        .expect("monitor");
    until("monitor holds the lease", || async { monitor.holds() }).await;
    let probes = monitor.probes();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        monitor.probes() >= probes + 5,
        "the monitor stopped probing"
    );
    let nodes = cluster.nodes().await.unwrap();
    let state = nodes
        .iter()
        .find(|(node, _, _)| node == "n28731")
        .map(|(_, _, state)| state.clone());
    cluster.slow_maintenance("n28731", None);
    monitor.shutdown().await;
    assert_eq!(
        state.as_deref(),
        Some("up"),
        "slow maintenance reads made the monitor miss a healthy node"
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Step 11 review, issue 3: the position sweep reads every copy at once, so
/// two slow copies on :28731 cost one read bound, not two. Once :28731 is
/// `down` the sweep does not read there at all.
#[tokio::test]
async fn the_sweep_reads_at_once_and_skips_down_nodes() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    quiet.sweep = Duration::ZERO;
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    for key in 0..4_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "a")])
            .await
            .unwrap();
    }
    // The first sweep reads every copy; the slow ones come after it.
    layout.sweep_now().await.unwrap();
    cluster.slow_maintenance("n28731", Some(Duration::from_secs(2)));
    let at = Instant::now();
    layout.sweep_now().await.unwrap();
    let parallel = at.elapsed();
    assert!(
        parallel < Duration::from_millis(750),
        "two slow copies were read one after the other ({parallel:?})"
    );
    cluster
        .upsert_node("n28731", "search", node_url("n28731"), "z1", 1, "down")
        .await
        .unwrap();
    until("the layout saw :28731 down", || async {
        layout.down_for("n28731").is_some()
    })
    .await;
    let at = Instant::now();
    layout.sweep_now().await.unwrap();
    let skipped = at.elapsed();
    assert!(
        skipped < Duration::from_millis(300),
        "the sweep read copies on a down node ({skipped:?})"
    );
    cluster.slow_maintenance("n28731", None);
    cluster
        .upsert_node("n28731", "search", node_url("n28731"), "z1", 1, "up")
        .await
        .unwrap();
    finish(&cluster, &scratch).await;
    drop(layout);
}

fn copy_state_of(copies: &[surrealastic::CopyRow], node: &str) -> String {
    copies
        .iter()
        .find(|copy| copy.node_id == node)
        .map(|copy| copy.state.clone())
        .unwrap_or_default()
}

async fn shard_position(cluster: &Cluster, node: &str, database: &str) -> i64 {
    let text = q(
        cluster,
        node,
        database,
        "SELECT VALUE applied_lsn FROM _repl:state;",
    )
    .await;
    text.trim_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(0)
}

/// Monitor review M5: :28732's copy is being caught up when the monitor marks
/// :28732 `down`. The job stops at its next batch, the copy stays `lagging`
/// below the head, and it is not sent the entries written after. Back `up`,
/// it catches up to the head.
#[tokio::test]
async fn a_catch_up_stops_when_its_node_goes_down() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    quiet.catchup_batch = 1;
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let layout = Arc::new(layout);
    let shard = &scratch.shards[0];
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    cluster.set_fault(&shard.set_id, "n28732", Some(Fault::DropConnection));
    for key in 1..5_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "a")])
            .await
            .unwrap();
    }
    until(":28732 lagging", || async {
        copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732") == "lagging"
    })
    .await;
    let start = shard_position(&cluster, "n28732", &shard.database).await;
    let head = shard_position(&cluster, "n28731", &shard.database).await;
    assert!(start + 2 < head, "not far enough behind: {start} of {head}");
    cluster.set_fault(&shard.set_id, "n28732", Some(Fault::HoldSend));
    let job = tokio::spawn({
        let layout = Arc::clone(&layout);
        let set_id = shard.set_id.clone();
        async move { layout.catch_up(&set_id).await }
    });
    until("the catch-up send is held", || async {
        cluster.hold_sends(&shard.set_id, "n28732") > 0
    })
    .await;
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "down")
        .await
        .unwrap();
    until("the layout saw :28732 down", || async {
        layout.down_for("n28732").is_some()
    })
    .await;
    layout
        .write(Body::new(), vec![row_item(9, "b")])
        .await
        .unwrap();
    cluster.set_fault(&shard.set_id, "n28732", None);
    let _ = tokio::time::timeout(Duration::from_secs(10), job)
        .await
        .expect("job ended");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let reached = shard_position(&cluster, "n28732", &shard.database).await;
    let head = shard_position(&cluster, "n28731", &shard.database).await;
    assert!(
        reached <= start + 1,
        "the catch-up kept going after :28732 went down: {start} -> {reached} of {head}"
    );
    assert_eq!(
        copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732"),
        "lagging",
        "a copy on a down node was set in_sync"
    );
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    until(":28732 caught up", || async {
        layout.catch_up(&shard.set_id).await.is_ok()
            && copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732") == "in_sync"
    })
    .await;
    assert_eq!(
        shard_position(&cluster, "n28732", &shard.database).await,
        shard_position(&cluster, "n28731", &shard.database).await
    );
    finish(&cluster, &scratch).await;
}

/// Monitor review M6: :28732's row says `down`, no monitor runs to correct it,
/// and this process's own probe keeps reaching :28732. After `REPL_DOWN_MS` of
/// that since the row changed, the layout treats it as up and catches its copy
/// up, while the row still says `down`. Reach from before the change does not
/// count.
#[tokio::test]
async fn a_stale_down_row_gives_way_to_the_layout_probe() {
    let _guard = gate().await;
    let mut fast = config();
    fast.probe = Duration::from_millis(200);
    fast.down = Duration::from_secs(2);
    fast.sweep = Duration::ZERO;
    let cluster = Cluster::connect(&world().pg, fast).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let shard = &scratch.shards[0];
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    // The probe has reached :28732 for longer than `REPL_DOWN_MS` before the
    // row changes. That reach does not count: the new `down` still holds.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "down")
        .await
        .unwrap();
    until(":28732 lagging", || async {
        copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732") == "lagging"
    })
    .await;
    let marked = Instant::now();
    layout
        .write(Body::new(), vec![row_item(1, "a")])
        .await
        .unwrap();
    until(":28732 back in sync", || async {
        copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732") == "in_sync"
    })
    .await;
    assert!(
        marked.elapsed() >= Duration::from_millis(1500),
        "the down row was ignored at once ({:?})",
        marked.elapsed()
    );
    let row = cluster
        .nodes()
        .await
        .unwrap()
        .into_iter()
        .find(|(node, _, _)| node == "n28732")
        .map(|(_, _, state)| state);
    assert_eq!(row.as_deref(), Some("down"), "something rewrote the row");
    assert_eq!(
        shard_position(&cluster, "n28732", &shard.database).await,
        shard_position(&cluster, "n28731", &shard.database).await
    );
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Monitor review M4: the replacement delay counts from `repl_node.state_at`,
/// so a layout opened after the node went down sees the whole time down.
#[tokio::test]
async fn the_down_time_comes_from_state_at() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    drop(layout);
    let pool = sqlx::PgPool::connect(&world().pg).await.expect("pool");
    sqlx::query(
        "UPDATE repl_node SET state = 'down', state_at = now() - interval '45 seconds'
          WHERE node_id = 'n28732'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let reopened = Layout::open(cluster.clone(), &scratch.db_id, "holder", None)
        .await
        .expect("reopen");
    let down = reopened.down_for("n28732").expect("down at open");
    assert!(
        down >= Duration::from_secs(44),
        "the delay restarted with the new writer ({down:?})"
    );
    sqlx::query("UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id = 'n28732'")
        .execute(&pool)
        .await
        .unwrap();
    until("the layout saw :28732 up", || async {
        reopened.down_for("n28732").is_none()
    })
    .await;
    drop(reopened);
    finish(&cluster, &scratch).await;
}

/// Monitor review M3: a probe round is stuck (held, as in a long refill).
/// :28732 comes back `up`, which wakes the probe task, and the round it runs
/// waits on the hold. The node watch did not run that round itself, so when
/// :28732 goes `down` right after, its copy is marked `lagging` at once.
#[tokio::test]
async fn a_held_probe_round_does_not_delay_a_down() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    quiet.sweep = Duration::ZERO;
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let shard = &scratch.shards[0];
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "suspect")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    layout.hold_probe(true);
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    until("the up woke the probe task", || async {
        layout.probe_waiting()
    })
    .await;
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "down")
        .await
        .unwrap();
    let marked = Instant::now();
    until(":28732 lagging while the round is held", || async {
        copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732") == "lagging"
    })
    .await;
    assert!(
        marked.elapsed() < Duration::from_secs(2),
        "the down waited ({:?})",
        marked.elapsed()
    );
    assert!(layout.probe_waiting(), "the held round ended early");
    layout.hold_probe(false);
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    until(":28732 in sync", || async {
        copy_state_of(&cluster.copies(&shard.set_id).await.unwrap(), "n28732") == "in_sync"
    })
    .await;
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Monitor review M2: two layouts and a router on one cluster share one
/// `LISTEN repl_map`, and one notice costs one `repl_node` read, not one per
/// layout. Both layouts still see the change.
#[tokio::test]
async fn layouts_share_one_listener() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    quiet.sweep = Duration::ZERO;
    quiet.map_reload = Duration::from_secs(3600);
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (first, one) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let (second, two) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let router = surrealastic::Router::start(cluster.clone())
        .await
        .expect("router");
    until("the listener is up", || async {
        cluster.map_listens() >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(cluster.map_listens(), 1, "more than one listener");
    let loads = cluster.node_loads();
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "down")
        .await
        .unwrap();
    until("both layouts saw :28732 down", || async {
        first.down_for("n28732").is_some() && second.down_for("n28732").is_some()
    })
    .await;
    // The down makes each layout write its copy `lagging`, which sends more
    // notices. Each notice is one read for the whole process.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let notices_read = cluster.node_loads() - loads;
    assert!(
        notices_read <= 3,
        "{notices_read} node reads for one down and two copy writes"
    );
    assert_eq!(cluster.map_listens(), 1, "a layout opened its own listener");
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    until("both layouts saw :28732 up", || async {
        first.down_for("n28732").is_none() && second.down_for("n28732").is_none()
    })
    .await;
    drop(router);
    finish(&cluster, &one).await;
    finish(&cluster, &two).await;
    drop(first);
    drop(second);
}

/// Monitor review L2: the position sweep remembers only the copies it just
/// swept. A copy it skips (its node is `down`) is dropped, and comes back on
/// the next sweep that reads it.
#[tokio::test]
async fn the_sweep_forgets_copies_it_no_longer_sweeps() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    quiet.sweep = Duration::ZERO;
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    layout.sweep_now().await.unwrap();
    // The commit set on g8000, and the shard on both search nodes.
    assert_eq!(layout.swept_copies(), 3);
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "down")
        .await
        .unwrap();
    until("the layout saw :28732 down", || async {
        layout.down_for("n28732").is_some()
    })
    .await;
    layout.sweep_now().await.unwrap();
    assert_eq!(
        layout.swept_copies(),
        2,
        "a skipped copy stayed in the sweep"
    );
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    until("the layout saw :28732 up", || async {
        layout.down_for("n28732").is_none()
    })
    .await;
    layout.sweep_now().await.unwrap();
    assert_eq!(layout.swept_copies(), 3);
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Monitor review T3: a copy written since the last sweep stores the position
/// its write replies gave, without a read. Maintenance reads on :28731 time
/// out here, so only that branch can move its stored position to the head.
#[tokio::test]
async fn the_sweep_stores_a_written_copy_without_reading_it() {
    let _guard = gate().await;
    let mut quiet = config();
    quiet.probe = Duration::from_secs(3600);
    quiet.sweep = Duration::ZERO;
    let cluster = Cluster::connect(&world().pg, quiet).await.expect("cluster");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let shard = &scratch.shards[0];
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    layout.sweep_now().await.unwrap();
    let stored = |cluster: Cluster, set_id: String| async move {
        cluster
            .copies(&set_id)
            .await
            .unwrap()
            .into_iter()
            .find(|copy| copy.node_id == "n28731")
            .map(|copy| copy.applied_lsn)
            .unwrap()
    };
    let before = stored(cluster.clone(), shard.set_id.clone()).await;
    assert_eq!(
        before,
        shard_position(&cluster, "n28731", &shard.database).await
    );
    cluster.slow_maintenance("n28731", Some(Duration::from_secs(2)));
    for key in 1..4_i64 {
        layout
            .write(Body::new(), vec![row_item(key, "b")])
            .await
            .unwrap();
    }
    // A write returns once one copy acks, so this copy's last reply can land
    // just after a sweep; the next sweep stores it. Every sweep here reads
    // nothing on :28731 (each read outlives its bound).
    let head = shard_position(&cluster, "n28732", &shard.database).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut after = before;
    while after != head {
        assert!(
            Instant::now() < deadline,
            "the written copy was not stored ({before} -> {after}, head {head})"
        );
        layout.sweep_now().await.unwrap();
        after = stored(cluster.clone(), shard.set_id.clone()).await;
    }
    cluster.slow_maintenance("n28731", None);
    assert_eq!(
        after,
        shard_position(&cluster, "n28731", &shard.database).await
    );
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Review M1 / E8: degenerate map rows (`ack = 0`, `shard_count = 0`) are
/// refused by `upsert_set`, DDL `CHECK` constraints, `Layout::open`,
/// `store::migrate`, and `Writer::write` (never a silent `Ok`, never a panic).
#[tokio::test]
async fn degenerate_map_rows_are_refused() {
    let _guard = gate().await;
    let cluster = Cluster::connect(&world().pg, config())
        .await
        .expect("cluster");
    let pool = sqlx::PgPool::connect(&world().pg).await.expect("pg");
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731"]], None, None).await;
    let commit_set = format!("{}:commit", scratch.db_id);

    // E8: `upsert_set` refuses `ack = 0`.
    let bad_set = SetRow {
        set_id: format!("{}:bad", scratch.db_id),
        pool: "graph".into(),
        namespace: NS.into(),
        database: "bad_db".into(),
        copies: 1,
        ack: 0,
        lease: "bad_lease".into(),
    };
    let err = cluster
        .upsert_set(&bad_set)
        .await
        .expect_err("upsert_set must refuse ack = 0")
        .to_string();
    assert!(
        err.contains(&bad_set.set_id) && err.contains("ack 0"),
        "{err}"
    );

    // DDL CHECK constraints reject `ack = 0` and `shard_count = 0`.
    let err = sqlx::query("UPDATE repl_set SET ack = 0 WHERE set_id = $1")
        .bind(&commit_set)
        .execute(&pool)
        .await
        .expect_err("CHECK must reject ack = 0")
        .to_string();
    assert!(err.contains("repl_set_copies_ack_check"), "{err}");

    let err = sqlx::query("UPDATE layout_db SET shard_count = 0 WHERE db_id = $1")
        .bind(&scratch.db_id)
        .execute(&pool)
        .await
        .expect_err("CHECK must reject shard_count = 0")
        .to_string();
    assert!(err.contains("layout_db_shard_count_check"), "{err}");

    // Simulate a pre-migration row with `ack = 0`: `write` with
    // `RejectBodyAlways` on every copy must return `Err` (never `Ok`), and
    // `Cluster::connect` (migration) must fail loudly naming the constraint.
    sqlx::query("ALTER TABLE repl_set DROP CONSTRAINT repl_set_copies_ack_check")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repl_set SET ack = 0 WHERE set_id = $1")
        .bind(&commit_set)
        .execute(&pool)
        .await
        .unwrap();
    let commit_copies = cluster.copies(&commit_set).await.unwrap();
    for copy in &commit_copies {
        cluster.set_fault(&commit_set, &copy.node_id, Some(Fault::RejectBodyAlways));
    }
    let write_res = layout.write(Body::new(), vec![row_item(1, "x")]).await;
    for copy in &commit_copies {
        cluster.set_fault(&commit_set, &copy.node_id, None);
    }
    assert!(
        write_res.is_err(),
        "write with ack = 0 and RejectBodyAlways must fail, got {write_res:?}"
    );
    let mig_err = match Cluster::connect(&world().pg, config()).await {
        Ok(_) => panic!("migrate must fail on existing ack = 0 row"),
        Err(err) => format!("{err:#}"),
    };
    assert!(mig_err.contains("repl_set_copies_ack_check"), "{mig_err}");
    sqlx::query("UPDATE repl_set SET ack = 1 WHERE set_id = $1")
        .bind(&commit_set)
        .execute(&pool)
        .await
        .unwrap();
    let _ = Cluster::connect(&world().pg, config()).await.unwrap();

    // Simulate a pre-migration row with `shard_count = 0`: `Layout::open` must
    // return `Err` naming the layout (never panic), and `Cluster::connect`
    // (migration) must fail loudly naming the constraint.
    drop(layout);
    sqlx::query("ALTER TABLE layout_db DROP CONSTRAINT layout_db_shard_count_check")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE layout_db SET shard_count = 0 WHERE db_id = $1")
        .bind(&scratch.db_id)
        .execute(&pool)
        .await
        .unwrap();
    let open_err = match Layout::open(cluster.clone(), &scratch.db_id, "m1-test", None).await {
        Ok(_) => panic!("Layout::open must refuse shard_count = 0"),
        Err(err) => err.to_string(),
    };
    assert!(
        open_err.contains(&scratch.db_id) && open_err.contains("shard_count 0"),
        "{open_err}"
    );
    let mig_err = match Cluster::connect(&world().pg, config()).await {
        Ok(_) => panic!("migrate must fail on existing shard_count = 0 row"),
        Err(err) => format!("{err:#}"),
    };
    assert!(mig_err.contains("layout_db_shard_count_check"), "{mig_err}");
    sqlx::query("UPDATE layout_db SET shard_count = 1 WHERE db_id = $1")
        .bind(&scratch.db_id)
        .execute(&pool)
        .await
        .unwrap();
    let _ = Cluster::connect(&world().pg, config()).await.unwrap();

    finish(&cluster, &scratch).await;
}

/// review H14 / D9: with `trim_graph = false`, `layout.retain()` trims
/// `_layout_commit` by its own floor on a graph commit set while keeping
/// `_repl_log` whole until step 14 archives it.
#[tokio::test]
async fn graph_commit_set_trims_queue_without_trimming_log() {
    let _guard = gate().await;
    let mut cfg = config();
    cfg.retain_log = true;
    cfg.trim_graph = false;
    let cluster = Cluster::connect(&world().pg, cfg).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;
    let keys: Vec<i64> = (1..=20).collect();
    for &key in &keys {
        layout
            .write(Body::new(), vec![row_item(key, "v")])
            .await
            .unwrap();
    }
    until_rows(&cluster, &scratch, &keys).await;
    layout.retain().await.unwrap();
    let queue = queue_rows(&cluster, &scratch).await;
    for lsn in 1..=19_i64 {
        assert!(
            !queue.contains(&format!("_layout_commit:{lsn}")),
            "retention left _layout_commit:{lsn} on graph copy: {queue}"
        );
    }
    let log = q(
        &cluster,
        "g8000",
        &scratch.commit_db,
        "SELECT VALUE id FROM _repl_log;",
    )
    .await;
    for lsn in 1..=20_i64 {
        assert!(
            log.contains(&format!("_repl_log:{lsn}")),
            "retention trimmed _repl_log:{lsn} with trim_graph = false: {log}"
        );
    }
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// review H17 / D12: draining a node when no spare zone exists to preserve
/// `set.copies` must keep the draining copy instead of silently shrinking
/// redundancy; `remove_node` remains the operator's force path.
#[tokio::test]
async fn drain_below_copies_keeps_copy_until_remove_node() {
    let _guard = gate().await;
    let mut cfg = config();
    cfg.place = true;
    cfg.probe = Duration::from_millis(200);
    let cluster = Cluster::connect(&world().pg, cfg).await.expect("cluster");
    let pool = sqlx::PgPool::connect(&world().pg).await.unwrap();
    sqlx::query(
        "UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id IN ('n28731', 'n28732')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    layout
        .write(Body::new(), vec![row_item(1, "v")])
        .await
        .unwrap();
    until_rows(&cluster, &scratch, &[1]).await;

    let set_id = shard_set_id(&scratch.db_id, 1, 0);
    assert!(cluster.drain_node("n28732").await.unwrap(), "drain n28732");

    // Give placement + watch_nodes several cycles to react to the drain.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let nodes_after_drain: Vec<String> =
        sqlx::query_scalar("SELECT node_id FROM repl_copy WHERE set_id = $1 ORDER BY node_id")
            .bind(&set_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    if nodes_after_drain != vec!["n28731", "n28732"] {
        let _ = sqlx::query(
            "UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id = 'n28732'",
        )
        .execute(&pool)
        .await;
        finish(&cluster, &scratch).await;
        drop(layout);
        panic!("draining n28732 with no spare zone must keep its copy, got {nodes_after_drain:?}");
    }

    // Operator force path: remove_node removes the copy even below set.copies.
    assert!(
        cluster.remove_node("n28732").await.unwrap(),
        "remove n28732"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut nodes_after_remove: Vec<String> = Vec::new();
    while Instant::now() < deadline {
        nodes_after_remove =
            sqlx::query_scalar("SELECT node_id FROM repl_copy WHERE set_id = $1 ORDER BY node_id")
                .bind(&set_id)
                .fetch_all(&pool)
                .await
                .unwrap();
        if nodes_after_remove == vec!["n28731"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ =
        sqlx::query("UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id = 'n28732'")
            .execute(&pool)
            .await;
    finish(&cluster, &scratch).await;
    drop(layout);
    assert_eq!(
        nodes_after_remove,
        vec!["n28731"],
        "remove_node must still remove the copy"
    );
}

#[tokio::test]
async fn multi_chunk_collision_fans_out_committed_chunk() {
    let _guard = gate().await;
    let mut cfg = config();
    cfg.entry_docs = 256;
    let cluster = Cluster::connect(&world().pg, cfg).await.expect("cluster");
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"], vec!["n28731", "n28732"]],
        None,
        None,
    )
    .await;

    // Seed key 260 with a different item name so chunk 2 collides on key 260.
    let first = layout
        .write(Body::new(), vec![row_item(260, "existing")])
        .await
        .unwrap();
    assert_eq!(first, 1);

    let items: Vec<Item> = (1..=300)
        .map(|k| row_item(k, &format!("doc-{k}")))
        .collect();
    let err = layout
        .write(Body::new(), items)
        .await
        .expect_err("chunk 2 must fail on key 260 collision");
    assert!(err.to_string().contains("key collision"), "{err:#}");

    // Chunk 1 (lsn 2, keys 1..=256) committed and must be fanned out to the shards.
    let chunk1_keys: Vec<i64> = (1..=256).collect();
    until_rows(&cluster, &scratch, &chunk1_keys).await;
    let lag = layout.lag().await.unwrap();
    for entry in &lag {
        assert_eq!(
            entry.behind, 0,
            "shard {} cursor did not reach chunk 1 lsn: {lag:?}",
            entry.shard
        );
    }

    finish(&cluster, &scratch).await;
    drop(layout);
}

/// Whether a `raw` answer holds `text` as a string, in either quote style
/// SurrealDB prints one in.
fn quotes(text: &str, value: &str) -> bool {
    text.contains(&format!("'{value}'")) || text.contains(&format!("\"{value}\""))
}

/// The `heading` table with an assertion that refuses `refused`.
fn heading_schema(refused: &str) -> Vec<String> {
    vec![
        "DEFINE TABLE IF NOT EXISTS heading SCHEMAFULL;".into(),
        format!("DEFINE FIELD IF NOT EXISTS text ON heading TYPE string ASSERT $value != \"{refused}\";"),
        "DEFINE FIELD IF NOT EXISTS body ON heading TYPE string;".into(),
    ]
}

/// Wipe the database of shard 0 on both copies, the one each copy serves
/// now (a refill switches a copy to its second database): a shard refill
/// fills an empty shard (`refuse_filled`).
async fn wipe_shard(cluster: &Cluster, scratch: &Scratch) {
    for node in ["n28731", "n28732"] {
        let live = cluster
            .live_database(node, &scratch.shards[0].database)
            .await;
        remove_database(cluster, node, node_url(node), NS, &live)
            .await
            .unwrap();
    }
}

async fn shard_rows(cluster: &Cluster, scratch: &Scratch, sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    for node in ["n28731", "n28732"] {
        out.push(q(cluster, node, &scratch.shards[0].database, sql).await);
    }
    out
}

/// scale-audit M7 (D6): a shard body every copy refuses (a search schema
/// `ASSERT` added by `define_on`) is parked, not re-sent every pump tick
/// behind the shard's whole queue. The sends stop, later commits apply on
/// the shard, and the set is yellow with the reason on its copies.
#[tokio::test]
async fn a_body_every_copy_refuses_is_parked_and_the_shard_moves_on() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let scratch = Arc::new(scratch);
    let set = scratch.shards[0].set_id.clone();
    layout
        .define_on(&set, &heading_schema("x"))
        .await
        .expect("schema on both copies");

    // Commit 1 carries the body both copies refuse. It is acked on the commit
    // set; the fan-out to the shard is what every copy rejects.
    let bad = layout
        .write(Body::new(), vec![heading_item("x")])
        .await
        .expect("acked on the commit set");
    commit_is_number(bad);
    let sends = |cluster: &Cluster| {
        (
            cluster.sends_to(&set, "n28731"),
            cluster.sends_to(&set, "n28732"),
        )
    };
    let first = sends(&cluster);
    // Five pump ticks: nothing more is sent for the parked body.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let later = sends(&cluster);
    assert_eq!(
        first, later,
        "the pump re-sends the refused body every 200 ms: {first:?} then {later:?}"
    );

    // Commit 2 lands on the shard: the parked body is not in its way.
    let good = layout
        .write(Body::new(), vec![row_item(1, "later")])
        .await
        .expect("acked on the commit set");
    assert!(good > bad);
    until("later commit on both copies", || {
        let cluster = cluster.clone();
        let scratch = Arc::clone(&scratch);
        async move {
            shard_rows(&cluster, &scratch, "SELECT VALUE n FROM row;")
                .await
                .iter()
                .all(|rows| rows.contains('1'))
        }
    })
    .await;
    for headings in shard_rows(&cluster, &scratch, "SELECT VALUE text FROM heading;").await {
        assert!(!quotes(&headings, "x"), "{headings}");
    }
    let lag = layout.lag().await.unwrap();
    assert_eq!(lag[0].behind, 0, "{lag:?}");
    let read = layout
        .read("SELECT VALUE n FROM row;", Some(good))
        .await
        .expect("read");
    assert!(read.partial.is_empty(), "{:?}", read.partial);
    assert!(read.rows.contains('1'), "{}", read.rows);

    // The condition is visible: the set is yellow, and the reason is on its
    // copies, which stay in sync (the body is bad, not the copy).
    until("the set is yellow", || {
        let cluster = cluster.clone();
        let set = set.clone();
        async move { cluster.health(&set).await.ok() == Some(Health::Yellow) }
    })
    .await;
    let copies = cluster.copies(&set).await.unwrap();
    assert_eq!(copies.len(), 2, "{copies:?}");
    for copy in &copies {
        assert_eq!(copy.state, "in_sync", "{copy:?}");
        assert_eq!(copy.reason.as_deref(), Some("parked"), "{copy:?}");
    }
    assert_ne!(
        cluster.pool_health("search").await.unwrap(),
        Health::Green,
        "the pool reads the parked set"
    );
    // The shard's dead-letter list names the commit and the item, with why,
    // and the commit left the queue.
    let parked = layout.parked(0).await;
    assert_eq!(
        parked.iter().map(|p| (p.commit, p.key)).collect::<Vec<_>>(),
        vec![(bad, 0)],
        "{parked:?}"
    );
    assert!(!parked[0].reason.is_empty(), "{parked:?}");
    assert_eq!(layout.parks(), 1);
    assert!(
        layout.queued(0).await.is_empty(),
        "the parked commit left the queue"
    );

    finish(&cluster, &scratch).await;
    drop(layout);
}

/// scale-audit M7 (D6): a park backs the pump off only when it repeats, a
/// commit that lands ends the run, and the pump itself leaves the shard
/// alone for the wait.
#[tokio::test]
async fn repeated_parks_back_the_pump_off() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let (layout, scratch) = scratch(&cluster, &[vec!["n28731", "n28732"]], None, None).await;
    let layout = Arc::new(layout);
    let scratch = Arc::new(scratch);
    let set = scratch.shards[0].set_id.clone();
    layout
        .define_on(&set, &heading_schema("x"))
        .await
        .expect("schema on both copies");

    // Three commits in a row carry the refused body: a first park costs the
    // pump nothing beyond its tick, and each repeat doubles the wait.
    for (n, wait) in [200, 400, 800].into_iter().enumerate() {
        layout
            .write(Body::new(), vec![heading_item("x")])
            .await
            .expect("acked on the commit set");
        assert_eq!(layout.parks(), n as u64 + 1);
        assert_eq!(layout.park_backoff(0), Duration::from_millis(wait));
    }
    let parked = layout.parked(0).await;
    assert_eq!(
        parked.iter().map(|p| (p.commit, p.key)).collect::<Vec<_>>(),
        vec![(1, 0), (2, 0), (3, 0)],
        "{parked:?}"
    );

    // A commit that carries items for the shard and parks none ends the run
    // of parks; the next refused body starts again from one tick.
    layout
        .write(Body::new(), vec![row_item(1, "ok")])
        .await
        .expect("acked on the commit set");
    assert_eq!(layout.park_backoff(0), Duration::ZERO);
    layout
        .write(Body::new(), vec![heading_item("x")])
        .await
        .expect("acked on the commit set");
    assert_eq!(layout.park_backoff(0), Duration::from_millis(200));
    layout
        .write(Body::new(), vec![row_item(3, "ok")])
        .await
        .expect("acked on the commit set");
    assert_eq!(layout.park_backoff(0), Duration::ZERO);

    // The pump itself waits. Held, and with the shard's apply lock taken,
    // six commits queue; released, it parks the six and then leaves the shard
    // alone for 6.4 s, so a seventh commit queued after that drain lands
    // only once the wait is over.
    let before = layout.parks();
    layout.hold_pump(true);
    let lock = layout.lock_apply(0).await;
    let mut writes = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let layout = Arc::clone(&layout);
        writes.spawn(async move {
            layout
                .write(Body::new(), vec![heading_item("x")])
                .await
                .expect("acked on the commit set");
        });
    }
    while writes.join_next().await.is_some() {}
    assert_eq!(layout.queued(0).await.len(), 6);
    drop(lock);
    layout.hold_pump(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    while layout.parks() < before + 6 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(layout.parks(), before + 6, "the pump parked the six");
    assert_eq!(layout.park_backoff(0), Duration::from_millis(6400));
    let lock = layout.lock_apply(0).await;
    let seventh = layout
        .write(Body::new(), vec![row_item(2, "after")])
        .await
        .expect("acked on the commit set");
    drop(lock);
    assert_eq!(layout.queued(0).await, vec![seventh]);
    // About 1.5 s after the parks: well inside the back-off.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        layout.queued(0).await,
        vec![seventh],
        "the pump drained the shard during its back-off"
    );
    until("the pump drained the shard after its back-off", || {
        let layout = Arc::clone(&layout);
        async move { layout.queued(0).await.is_empty() }
    })
    .await;
    until("row:2 on both copies", || {
        let cluster = cluster.clone();
        let scratch = Arc::clone(&scratch);
        async move {
            shard_rows(&cluster, &scratch, "SELECT VALUE n FROM row;")
                .await
                .iter()
                .all(|rows| rows.contains('2'))
        }
    })
    .await;
    assert_eq!(layout.park_backoff(0), Duration::ZERO);

    finish(&cluster, &scratch).await;
}

/// scale-audit M7 (D6): a refill skips an item every copy refuses and
/// records it (a rebuilt copy has the owner's schema, so it refuses the body
/// again), writing the rest of the pack one item at a time; a later commit
/// that carries a body the schema takes clears the park, and a refill after
/// it lands every item.
#[tokio::test]
async fn a_refill_skips_a_parked_item_and_a_clean_refill_clears_the_park() {
    let _guard = gate().await;
    let cluster = cluster().await;
    let hooks = Arc::new(Hooks {
        rebuilds: AtomicUsize::new(0),
        lost: AtomicUsize::new(0),
        schema_calls: AtomicUsize::new(0),
        schema: heading_schema("x"),
    });
    let (layout, scratch) = scratch(
        &cluster,
        &[vec!["n28731", "n28732"]],
        None,
        Some(hooks.clone()),
    )
    .await;
    let scratch = Arc::new(scratch);
    let set = scratch.shards[0].set_id.clone();
    let commit = layout
        .write(Body::new(), vec![heading_item("x"), row_item(1, "kept")])
        .await
        .expect("acked on the commit set");
    // The engine refused the entry, so the whole pack is parked: the row
    // that shared it too. The engine's reason is kept.
    assert_eq!(layout.parks(), 1);
    let parked = layout.parked(0).await;
    assert_eq!(
        parked.iter().map(|p| (p.commit, p.key)).collect::<Vec<_>>(),
        vec![(commit, 0), (commit, 1)],
        "{parked:?}"
    );

    // The refill: both copies wiped, the item table still holding the
    // refused body. It completes, lacks only that item (the row it wrote is
    // parked no more), and records the heading again, not twice.
    wipe_shard(&cluster, &scratch).await;
    layout.refill(0).await.expect("refill completes");
    // Once per copy built: each engine refused the body on its own.
    assert_eq!(layout.parks(), 3, "the refill recorded the item it skipped");
    let parked = layout.parked(0).await;
    assert_eq!(
        parked.iter().map(|p| (p.commit, p.key)).collect::<Vec<_>>(),
        vec![(commit, 0)],
        "{parked:?}"
    );
    for rows in shard_rows(&cluster, &scratch, "SELECT VALUE n FROM row;").await {
        assert!(rows.contains('1'), "{rows}");
    }
    for headings in shard_rows(&cluster, &scratch, "SELECT VALUE text FROM heading;").await {
        assert!(!quotes(&headings, "x"), "{headings}");
    }
    until("the set is yellow", || {
        let cluster = cluster.clone();
        let set = set.clone();
        async move { cluster.health(&set).await.ok() == Some(Health::Yellow) }
    })
    .await;

    // The operator's repair: a later commit carries a body the schema takes.
    // It lands, the item is parked no more, and the set is not `parked`.
    layout
        .write(Body::new(), vec![heading_item("y")])
        .await
        .expect("acked on the commit set");
    until("the fixed heading on both copies", || {
        let cluster = cluster.clone();
        let scratch = Arc::clone(&scratch);
        async move {
            shard_rows(&cluster, &scratch, "SELECT VALUE text FROM heading;")
                .await
                .iter()
                .all(|headings| quotes(headings, "y"))
        }
    })
    .await;
    assert_eq!(layout.parks(), 3, "the fixed body landed");
    assert!(
        layout.parked(0).await.is_empty(),
        "{:?}",
        layout.parked(0).await
    );
    assert_eq!(layout.park_backoff(0), Duration::ZERO);
    let copies = cluster.copies(&set).await.unwrap();
    for copy in &copies {
        assert_eq!(copy.reason, None, "{copy:?}");
    }
    until("the set is green again", || {
        let cluster = cluster.clone();
        let set = set.clone();
        async move { cluster.health(&set).await.ok() == Some(Health::Green) }
    })
    .await;

    // A refill after that lands every item and leaves nothing parked.
    wipe_shard(&cluster, &scratch).await;
    layout.refill(0).await.expect("refill lands every item");
    assert!(layout.parked(0).await.is_empty());
    assert_eq!(cluster.health(&set).await.unwrap(), Health::Green);
    for headings in shard_rows(&cluster, &scratch, "SELECT VALUE text FROM heading;").await {
        assert!(
            quotes(&headings, "y") && !quotes(&headings, "x"),
            "{headings}"
        );
    }
    for rows in shard_rows(&cluster, &scratch, "SELECT VALUE n FROM row;").await {
        assert!(rows.contains('1'), "{rows}");
    }
    assert_eq!(hooks.rebuilds.load(Ordering::SeqCst), 0);
    assert_eq!(hooks.lost.load(Ordering::SeqCst), 0);

    finish(&cluster, &scratch).await;
}

/// scale-audit M8: a rebuild whose switch is done but whose tail meets
/// `node is down` leaves the copy `lagging`, not `failed`: the divergent
/// database is gone, and only the tail is missing. The commit set has two
/// copies. :28732's tip is planted above the head, so the next entry replies
/// `divergent` there. Both sends of that entry are held; :28732's is released
/// once the node's row says `down` (what the monitor writes past
/// `REPL_DOWN_MS`), so the reply marks the copy `failed` and rebuilds it
/// while the row is `down`. The rebuild's snapshot is held after its export
/// while one more commit lands, so a tail is needed once the switch is done,
/// and the tail loop meets `node is down`. The row goes `up`: the probe
/// catches the copy up, and it is `in_sync` in Postgres and in the writer's
/// memory, without a restart. The probe is held meanwhile: a probe round over
/// the `down` row would run `mark_down`, which forces a `failed` copy
/// `lagging` and would mask this.
#[tokio::test]
async fn a_rebuild_stopped_by_node_down_leaves_the_copy_lagging() {
    let _guard = gate().await;
    let mut fast = config();
    fast.probe = Duration::from_millis(200);
    let cluster = Cluster::connect(&world().pg, fast).await.expect("cluster");
    let (layout, scratch) =
        search_commit_scratch(&cluster, &["n28731", "n28732"], &[vec!["n28731", "n28732"]]).await;
    let layout = Arc::new(layout);
    let set = format!("{}:commit", scratch.db_id);
    let database = scratch.commit_db.clone();
    async fn same_logs(cluster: &Cluster, database: &str) -> bool {
        let a = logs(cluster, "n28731", database).await;
        !a.is_empty() && a == logs(cluster, "n28732", database).await
    }
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    until("both copies hold the first entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move { same_logs(cluster, &database).await }
    })
    .await;
    // :28732's tip is another history, above the head: the next entry is
    // `divergent` there. Both copies' sends of it are held.
    q(
        &cluster,
        "n28732",
        &database,
        "UPDATE _repl:state SET applied_lsn = 2, applied_fence = 0;",
    )
    .await;
    cluster.set_fault(&set, "n28731", Some(Fault::HoldSend));
    cluster.set_fault(&set, "n28732", Some(Fault::HoldSend));
    let write = tokio::spawn({
        let layout = Arc::clone(&layout);
        async move { layout.write(Body::new(), vec![row_item(1, "b")]).await }
    });
    until("both sends are held", || async {
        cluster.hold_sends(&set, "n28731") > 0 && cluster.hold_sends(&set, "n28732") > 0
    })
    .await;
    // The monitor's `down` while both replies are still held.
    layout.hold_probe(true);
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "down")
        .await
        .unwrap();
    until("the layout saw :28732 down", || async {
        layout.down_for("n28732").is_some()
    })
    .await;
    // :28732's reply reaches the writer before ack, while the row still says
    // `down`: the copy is `failed` and its rebuild starts.
    cluster.hold_snapshot_at(Some(SnapshotStage::Export));
    cluster.set_fault(&set, "n28732", None);
    until(
        "the rebuild's snapshot is held after its export",
        || async { cluster.snapshot_stage() == Some(SnapshotStage::Export) },
    )
    .await;
    // :28731's reply completes the ack, then one more commit lands on
    // :28731 while the snapshot is held: the tail is needed once the switch
    // is done.
    cluster.set_fault(&set, "n28731", None);
    tokio::time::timeout(Duration::from_secs(20), write)
        .await
        .expect("the write ended")
        .expect("the write task")
        .expect("acked on :28731");
    layout
        .write(Body::new(), vec![row_item(2, "c")])
        .await
        .unwrap();
    cluster.hold_snapshot_at(None);
    // The rebuild was on the copy's lane (the snapshot was held there): it
    // ended once the lane is free.
    until("the rebuild ended", || {
        let layout = Arc::clone(&layout);
        let set = set.clone();
        async move { !layout.is_catching(&set, "n28732").await }
    })
    .await;
    // The switch is done: the divergent database is gone and the copy is
    // merely behind, in Postgres and in memory.
    let row = cluster
        .copies(&set)
        .await
        .unwrap()
        .into_iter()
        .find(|copy| copy.node_id == "n28732")
        .expect("copy");
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref()),
        ("lagging", None),
        "after the switch the copy is {row:?}"
    );
    assert_eq!(
        layout.copy_state(&set, "n28732").await.as_deref(),
        Some("lagging"),
        "after the switch the writer's memory"
    );
    cluster
        .upsert_node("n28732", "search", node_url("n28732"), "z2", 1, "up")
        .await
        .unwrap();
    layout.hold_probe(false);
    until(":28732 is in_sync in Postgres and memory", || {
        let cluster = &cluster;
        let layout = Arc::clone(&layout);
        let set = set.clone();
        async move {
            let pg = cluster
                .copies(&set)
                .await
                .map(|copies| copy_state_of(&copies, "n28732") == "in_sync")
                .unwrap_or(false);
            pg && layout.copy_state(&set, "n28732").await.as_deref() == Some("in_sync")
        }
    })
    .await;
    until("both copies hold every entry", || {
        let cluster = &cluster;
        let database = database.clone();
        async move { same_logs(cluster, &database).await }
    })
    .await;
    assert_eq!(logs(&cluster, "n28731", &database).await, vec![1, 2, 3]);
    finish(&cluster, &scratch).await;
}

/// A layout whose commit set has its copies in the `search` pool, so
/// placement ranks the search nodes for it. The same shape as `scratch_with`.
async fn search_commit_scratch(
    cluster: &Cluster,
    commit_nodes: &[&'static str],
    homes: &[Vec<&'static str>],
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
            pool: "search".into(),
            namespace: NS.into(),
            database: commit_db.clone(),
            copies: commit_nodes.len() as i32,
            ack: 1,
            lease: lease.clone(),
        })
        .await
        .unwrap();
    for node in commit_nodes {
        cluster
            .upsert_copy(&commit_set, node, "in_sync")
            .await
            .unwrap();
    }
    let mut shards = Vec::new();
    for shard in 0..homes.len() as i32 {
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
            shard_count: homes.len() as i32,
            shard_count_next: None,
            replica_count: 1,
            shard_ack: 1,
        })
        .await
        .unwrap();
    let layout = Layout::open(cluster.clone(), &db_id, "holder", None)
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

/// scale-audit M8: a copy `failed` because it refused the same body again
/// after its rebuild (`refused_again`) is not left for good. Once
/// `REPL_REALLOCATE_DELAY_MS` passed, placement treats it as absent. The two
/// search nodes are both homes, so there is no node to place a copy on: the
/// copy is rebuilt in place, and leaves `failed` without a restart.
#[tokio::test]
async fn a_refused_again_copy_is_rebuilt_in_place_after_the_delay() {
    let _guard = gate().await;
    let delay = Duration::from_secs(2);
    let mut cfg = config();
    cfg.place = true;
    cfg.probe = Duration::from_millis(200);
    cfg.reallocate_delay = delay;
    let cluster = Cluster::connect(&world().pg, cfg).await.expect("cluster");
    let pool = sqlx::PgPool::connect(&world().pg).await.unwrap();
    sqlx::query(
        "UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id IN ('n28731', 'n28732')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (layout, scratch) =
        search_commit_scratch(&cluster, &["n28731", "n28732"], &[vec!["n28731", "n28732"]]).await;
    let commit_set = format!("{}:commit", scratch.db_id);
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    until_rows(&cluster, &scratch, &[0]).await;
    async fn row_of(cluster: &Cluster, set: &str) -> Option<(String, Option<String>)> {
        cluster
            .copies(set)
            .await
            .unwrap()
            .into_iter()
            .find(|copy| copy.node_id == "n28732")
            .map(|copy| (copy.state, copy.reason))
    }
    // :28732 refuses the body, and refuses it again after its rebuild.
    cluster.set_fault(&commit_set, "n28732", Some(Fault::RejectBodyAlways));
    let shots = cluster.snapshots();
    layout
        .write(Body::new(), vec![row_item(1, "b")])
        .await
        .expect("acked on :28731");
    let refused_again = Some(("failed".to_string(), Some("refused_again".to_string())));
    until(":28732 is failed{refused_again}", || async {
        row_of(&cluster, &commit_set).await == refused_again
    })
    .await;
    assert_eq!(
        cluster.snapshots(),
        shots + 1,
        "one rebuild, then the refusal"
    );
    cluster.set_fault(&commit_set, "n28732", None);
    let started = Instant::now();
    until(":28732 left failed", || async {
        row_of(&cluster, &commit_set)
            .await
            .is_some_and(|row| row.0 != "failed")
    })
    .await;
    until(":28732 is in_sync", || async {
        row_of(&cluster, &commit_set)
            .await
            .is_some_and(|row| row.0 == "in_sync")
    })
    .await;
    assert!(
        started.elapsed() < delay * 3 + Duration::from_secs(5),
        "the copy left failed after {:?}",
        started.elapsed()
    );
    until_rows(&cluster, &scratch, &[0, 1]).await;
    // The commit set's copy on :28732 holds the history again, from the
    // snapshot :28731 served.
    let mine = logs(&cluster, "n28732", &scratch.commit_db).await;
    assert_eq!(
        mine,
        logs(&cluster, "n28731", &scratch.commit_db).await,
        "the commit copies' logs differ"
    );
    assert_eq!(mine, vec![1, 2], "one refusal, one rebuild");
    // The repair's rebuild was the copy's second under this fence: the `b`
    // name. A joining copy would have served the set's own name.
    let fence = cluster
        .lease_fence(&format!("writer:{}", scratch.db_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cluster.live_database("n28732", &scratch.commit_db).await,
        format!("{}__n28732__f{fence}b", scratch.commit_db),
        "rebuilt in place, not by a new joining copy"
    );
    let nodes: Vec<String> =
        sqlx::query_scalar("SELECT node_id FROM repl_copy WHERE set_id = $1 ORDER BY node_id")
            .bind(&commit_set)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(nodes, vec!["n28731", "n28732"], "placement moved the copy");
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// scale-audit M8, the other half of the `refused_again` rule: with a spare
/// node, the copy is replaced, not rebuilt where it is. The third search node
/// (:28733) joins the pool. Once a home's copy of the two-copy commit set is
/// `failed{refused_again}` and `REPL_REALLOCATE_DELAY_MS` passed, placement
/// places a `joining` copy on the next ranked node (the one that is no home,
/// in the zone the homes do not use), and the `failed` copy goes once that one
/// is `in_sync`. The refusing node is up, so it then gets a fresh copy and
/// the replacement is removed: the homes are served again, all `in_sync`.
#[tokio::test]
async fn a_refused_again_copy_is_replaced_on_the_next_node_after_the_delay() {
    let _guard = gate().await;
    let delay = Duration::from_secs(2);
    let mut cfg = config();
    cfg.place = true;
    cfg.probe = Duration::from_millis(200);
    cfg.reallocate_delay = delay;
    let cluster = Cluster::connect(&world().pg, cfg).await.expect("cluster");
    let pool = sqlx::PgPool::connect(&world().pg).await.unwrap();
    sqlx::query(
        "UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id IN ('n28731', 'n28732')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let third = ("n28733", "http://127.0.0.1:28733");
    compose_up_search_2();
    wait_port(28733);
    cluster
        .upsert_node(third.0, "search", third.1, "z3", 1, "up")
        .await
        .unwrap();
    let (layout, scratch) =
        search_commit_scratch(&cluster, &["n28731", "n28732"], &[vec!["n28731", "n28732"]]).await;
    let commit_set = format!("{}:commit", scratch.db_id);
    let shard_set = scratch.shards[0].set_id.clone();
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    async fn members(pool: &sqlx::PgPool) -> Vec<Member> {
        sqlx::query_as::<_, (String, String, i32, String)>(
            "SELECT node_id, zone, weight, state FROM repl_node WHERE pool = 'search'",
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(node_id, zone, weight, state)| Member {
            node_id,
            zone,
            weight,
            state: NodeState::parse(&state),
        })
        .collect()
    }
    /// Node -> state, for the copies of `set`.
    async fn copies_of(
        pool: &sqlx::PgPool,
        set: &str,
    ) -> std::collections::BTreeMap<String, String> {
        sqlx::query_as::<_, (String, String)>(
            "SELECT node_id, state FROM repl_copy WHERE set_id = $1 ORDER BY node_id",
        )
        .bind(set)
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
    }
    /// The set holds exactly its homes' copies, all `in_sync`.
    async fn settled(pool: &sqlx::PgPool, set: &str) -> bool {
        let mut want = homes(set, 2, &members(pool).await);
        want.sort();
        let held = copies_of(pool, set).await;
        held.keys().cloned().collect::<Vec<_>>() == want
            && held.values().all(|state| state == "in_sync")
    }
    until("placement settled on the three nodes", || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let shard_set = shard_set.clone();
        async move { settled(pool, &commit_set).await && settled(pool, &shard_set).await }
    })
    .await;
    // The home whose copy refuses is the first in node order; the replacement
    // goes to the member that is no home (the zone the homes do not use).
    let mut homes_now = homes(&commit_set, 2, &members(&pool).await);
    homes_now.sort();
    let home = homes_now[0].clone();
    let spare = members(&pool)
        .await
        .into_iter()
        .map(|member| member.node_id)
        .find(|node| !homes_now.contains(node))
        .expect("a member that is no home");
    assert_ne!(spare, home);
    cluster.set_fault(&commit_set, &home, Some(Fault::RejectBodyAlways));
    layout
        .write(Body::new(), vec![row_item(1, "b")])
        .await
        .expect("acked on the other copy");
    async fn failed_again(pool: &sqlx::PgPool, set: &str, node: &str) -> bool {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT reason FROM repl_copy WHERE set_id = $1 AND node_id = $2 AND state = 'failed'",
        )
        .bind(set)
        .bind(node)
        .fetch_optional(pool)
        .await
        .unwrap()
        .flatten()
        .as_deref()
            == Some("refused_again")
    }
    until("the copy is failed{refused_again}", || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let home = home.clone();
        async move { failed_again(pool, &commit_set, &home).await }
    })
    .await;
    cluster.set_fault(&commit_set, &home, None);
    let started = Instant::now();
    until(&format!("a joining copy on {spare}"), || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let spare = spare.clone();
        async move { copies_of(pool, &commit_set).await.contains_key(&spare) }
    })
    .await;
    assert!(
        started.elapsed() < delay * 2 + Duration::from_secs(5),
        "the replacement came after {:?}",
        started.elapsed()
    );
    until("the homes are served again", || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        async move { settled(pool, &commit_set).await }
    })
    .await;
    assert!(
        started.elapsed() < delay * 3 + Duration::from_secs(5),
        "the homes were served again after {:?}",
        started.elapsed()
    );
    // The shard's copies, wherever placement put them, hold both rows.
    for node in copies_of(&pool, &shard_set).await.keys() {
        let database = scratch.shards[0].database.clone();
        let node = node.clone();
        let cluster = &cluster;
        until(&format!("{node} has rows [0, 1]"), || {
            let on = &cluster;
            let database = database.clone();
            let node = node.clone();
            async move {
                let url = if node == "n28733" {
                    third.1
                } else {
                    node_url(&node)
                };
                let live = on.live_database(&node, &database).await;
                let rows = raw(on, &node, url, NS, &live, "SELECT VALUE id FROM row;")
                    .await
                    .unwrap_or_default();
                rows.contains("row:0") && rows.contains("row:1")
            }
        })
        .await;
    }
    // The third node goes again, so the rest of this binary sees two nodes.
    for node in ["n28731", "n28732", "n28733"] {
        let url = if node == "n28733" {
            third.1
        } else {
            node_url(node)
        };
        for database in [&scratch.commit_db, &scratch.shards[0].database] {
            let _ = remove_database(&cluster, node, url, NS, database).await;
            for name in built_databases(&cluster, node, url, NS, database)
                .await
                .unwrap_or_default()
            {
                let _ = remove_database(&cluster, node, url, NS, &name).await;
            }
        }
    }
    cluster.remove_node(third.0).await.unwrap();
    finish(&cluster, &scratch).await;
    drop(layout);
}

/// scale-audit M20 (L20): a `joining` copy placement no longer wants is removed
/// at once, not once every wanted copy is `in_sync`; so is a `removed` node's
/// `lagging` copy. The third search node (:28733) joins the pool as the spare.
/// A home of the two-copy commit set goes `down` (its row; the probe is held)
/// past `REPL_REALLOCATE_DELAY_MS`: the spare gets a `joining` copy, whose fill
/// is held at its snapshot (a `joining` copy starts from a snapshot of the
/// source, scale-audit D13). The home's row goes back `up` while its copy is
/// still `lagging`, so the spare's copy is no longer wanted and `ready` is
/// false. The stray
/// `joining` row goes anyway: before the change it stayed, and `probe_set` kept
/// scheduling its catch-up, until the home reached `in_sync`. Then the home
/// goes `down` the same way and is `removed` while its copy is still
/// `lagging`: that row goes before `ready` too, while the spare's new
/// `joining` fill is still held.
#[tokio::test]
async fn an_aborted_joining_copy_is_removed() {
    let _guard = gate().await;
    let delay = Duration::from_secs(2);
    let mut cfg = config();
    cfg.place = true;
    cfg.probe = Duration::from_millis(200);
    cfg.reallocate_delay = delay;
    let cluster = Cluster::connect(&world().pg, cfg).await.expect("cluster");
    let pool = sqlx::PgPool::connect(&world().pg).await.unwrap();
    // The whole binary shares one Postgres, and the test before this one ends
    // with `remove_node("n28733")`: `upsert_node` leaves a `removed` row as it
    // is, so the row is set back by hand (a fresh Postgres has none yet).
    sqlx::query(
        "UPDATE repl_node SET state = 'up', state_at = now()
          WHERE node_id IN ('n28731', 'n28732', 'n28733')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let third = ("n28733", "http://127.0.0.1:28733");
    compose_up_search_2();
    wait_port(28733);
    cluster
        .upsert_node(third.0, "search", third.1, "z3", 1, "up")
        .await
        .unwrap();
    let (layout, scratch) =
        search_commit_scratch(&cluster, &["n28731", "n28732"], &[vec!["n28731", "n28732"]]).await;
    let commit_set = format!("{}:commit", scratch.db_id);
    let shard_set = scratch.shards[0].set_id.clone();
    layout
        .write(Body::new(), vec![row_item(0, "a")])
        .await
        .unwrap();
    async fn members(pool: &sqlx::PgPool) -> Vec<Member> {
        sqlx::query_as::<_, (String, String, i32, String)>(
            "SELECT node_id, zone, weight, state FROM repl_node WHERE pool = 'search'",
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(node_id, zone, weight, state)| Member {
            node_id,
            zone,
            weight,
            state: NodeState::parse(&state),
        })
        .collect()
    }
    /// Node -> state, for the copies of `set`.
    async fn copies_of(
        pool: &sqlx::PgPool,
        set: &str,
    ) -> std::collections::BTreeMap<String, String> {
        sqlx::query_as::<_, (String, String)>(
            "SELECT node_id, state FROM repl_copy WHERE set_id = $1 ORDER BY node_id",
        )
        .bind(set)
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
    }
    async fn state(pool: &sqlx::PgPool, set: &str, node: &str) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT state FROM repl_copy WHERE set_id = $1 AND node_id = $2",
        )
        .bind(set)
        .bind(node)
        .fetch_optional(pool)
        .await
        .unwrap()
        .flatten()
    }
    /// The node's row says `state` since now.
    async fn node_row(pool: &sqlx::PgPool, node: &str, state: &str) {
        sqlx::query("UPDATE repl_node SET state = $2, state_at = now() WHERE node_id = $1")
            .bind(node)
            .bind(state)
            .execute(pool)
            .await
            .unwrap();
    }
    /// The set holds exactly its homes' copies, all `in_sync`.
    async fn settled(pool: &sqlx::PgPool, set: &str) -> bool {
        let mut want = homes(set, 2, &members(pool).await);
        want.sort();
        let held = copies_of(pool, set).await;
        held.keys().cloned().collect::<Vec<_>>() == want
            && held.values().all(|state| state == "in_sync")
    }
    until("placement settled on the three nodes", || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let shard_set = shard_set.clone();
        async move { settled(pool, &commit_set).await && settled(pool, &shard_set).await }
    })
    .await;
    let mut homes_now = homes(&commit_set, 2, &members(&pool).await);
    homes_now.sort();
    let home = homes_now[0].clone();
    let spare = members(&pool)
        .await
        .into_iter()
        .map(|member| member.node_id)
        .find(|node| !homes_now.contains(node))
        .expect("a member that is no home");
    assert_ne!(spare, home);
    // A home `down` past the delay: its copy `lagging`, and a `joining` copy
    // on the spare whose fill is held. A `joining` copy starts from a snapshot
    // of the source (scale-audit D13): every snapshot is held at `L0`.
    cluster.hold_snapshots(true);
    layout.hold_probe(true);
    node_row(&pool, &home, "down").await;
    until(&format!("{home} is lagging"), || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let home = home.clone();
        async move { state(pool, &commit_set, &home).await.as_deref() == Some("lagging") }
    })
    .await;
    until(&format!("a joining copy on {spare}"), || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let spare = spare.clone();
        async move {
            copies_of(pool, &commit_set)
                .await
                .get(&spare)
                .map(String::as_str)
                == Some("joining")
        }
    })
    .await;
    until("the spare's fill is held", || {
        let cluster = &cluster;
        async move { cluster.snapshots_waiting() > 0 }
    })
    .await;
    // Back `up`, still `lagging` (the probe is held): the spare's copy is no
    // longer wanted and `ready` is false. The stray goes anyway.
    node_row(&pool, &home, "up").await;
    until("the layout saw the home up", || {
        let layout = &layout;
        let home = home.clone();
        async move { layout.down_for(&home).is_none() }
    })
    .await;
    until(
        &format!("the stray joining copy on {spare} is removed"),
        || {
            let pool = &pool;
            let commit_set = commit_set.clone();
            let spare = spare.clone();
            async move { state(pool, &commit_set, &spare).await.is_none() }
        },
    )
    .await;
    assert_eq!(
        state(&pool, &commit_set, &home).await.as_deref(),
        Some("lagging"),
        "the stray went before the home was in_sync (before ready)"
    );
    // Released: the home catches up from the other home; both sets settle.
    cluster.hold_snapshots(false);
    layout.hold_probe(false);
    until("the homes are served again", || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let shard_set = shard_set.clone();
        async move { settled(pool, &commit_set).await && settled(pool, &shard_set).await }
    })
    .await;
    // The home `down` again the same way, then `removed` while its copy is
    // still `lagging`: the spare is a home now and its new fill is held, so
    // `ready` is false. The `lagging` row goes anyway.
    cluster.hold_snapshots(true);
    layout.hold_probe(true);
    node_row(&pool, &home, "down").await;
    until(&format!("{home} is lagging again"), || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let home = home.clone();
        async move { state(pool, &commit_set, &home).await.as_deref() == Some("lagging") }
    })
    .await;
    until(&format!("a joining copy on {spare} again"), || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let spare = spare.clone();
        async move {
            copies_of(pool, &commit_set)
                .await
                .get(&spare)
                .map(String::as_str)
                == Some("joining")
        }
    })
    .await;
    until("the spare's fill is held again", || {
        let cluster = &cluster;
        async move { cluster.snapshots_waiting() > 0 }
    })
    .await;
    assert!(cluster.remove_node(&home).await.unwrap(), "remove {home}");
    until(&format!("{home}'s lagging copy is removed"), || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let home = home.clone();
        async move { state(pool, &commit_set, &home).await.is_none() }
    })
    .await;
    assert_eq!(
        copies_of(&pool, &commit_set)
            .await
            .get(&spare)
            .map(String::as_str),
        Some("joining"),
        "the lagging copy went before the spare was in_sync (before ready)"
    );
    // Released: the spare fills from the other home.
    cluster.hold_snapshots(false);
    layout.hold_probe(false);
    until("the spare is in_sync", || {
        let pool = &pool;
        let commit_set = commit_set.clone();
        let spare = spare.clone();
        async move { state(pool, &commit_set, &spare).await.as_deref() == Some("in_sync") }
    })
    .await;
    let _ = sqlx::query("UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id = $1")
        .bind(&home)
        .execute(&pool)
        .await;
    // The third node goes again, so the rest of this binary sees two nodes.
    for node in ["n28731", "n28732", "n28733"] {
        let url = if node == "n28733" {
            third.1
        } else {
            node_url(node)
        };
        for database in [&scratch.commit_db, &scratch.shards[0].database] {
            let _ = remove_database(&cluster, node, url, NS, database).await;
            for name in built_databases(&cluster, node, url, NS, database)
                .await
                .unwrap_or_default()
            {
                let _ = remove_database(&cluster, node, url, NS, &name).await;
            }
        }
    }
    cluster.remove_node(third.0).await.unwrap();
    finish(&cluster, &scratch).await;
    drop(layout);
}

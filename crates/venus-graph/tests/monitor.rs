//! ss-cluster step-monitor.
//! `cargo test -p venus-graph --test monitor` with profile `graph`.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use surrealastic::{shard_set_id, Cluster, Config, Health, Layout, Monitor, Router};
use venus_graph::{
    commit_set_id, db_id, ensure_wiki, migrate_allocation, open_writer, project, search,
    set_node_url, Doc, LAYOUT_EPOCH,
};

const MENTION: &str = "11111111-1111-4111-8111-111111111111";
const SHARED: &str = "monitorword";
/// :28732, compose service `surreal-search-1`.
const NODE: &str = "2";
const SERVICE: &str = "surreal-search-1";
const PROBE: Duration = Duration::from_secs(1);
const DOWN: Duration = Duration::from_secs(10);
const LEASE: Duration = Duration::from_secs(10);
const SWEEP: Duration = Duration::from_secs(2);

struct Env {
    pool: sqlx::PgPool,
    /// The layout and router. Its own probe is off (`REPL_PROBE_MS` one
    /// hour), so only the monitor's node states move its copies (T1, T2).
    cluster: Cluster,
    /// The monitors' cluster, probing every `PROBE`.
    watch: Cluster,
    layout: Layout,
    router: Router,
    ws: String,
    jobs: std::sync::atomic::AtomicU32,
}

/// Serialize tests in this file because they share Postgres DDL and containers.
fn serial() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// H16 regression: position sweeps must not storm `NOTIFY repl_map` / `node_loads`.
#[cfg(feature = "fault")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sweep_does_not_storm_node_loads() {
    let _guard = serial().lock().await;
    let world = world();
    let ws = format!("h16{}", std::process::id());
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    ensure_wiki(&world.pg, &ws, 2, 1).await.expect("wiki");
    let mut cfg = layout_config();
    cfg.sweep = Duration::from_secs(1);
    let cluster = Cluster::connect(&world.pg, cfg).await.expect("cluster");
    let layout = open_writer(&cluster, &ws, "venus-graph-h16")
        .await
        .expect("open")
        .expect("lease");
    let router = Router::start(cluster.clone()).await.expect("router");
    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let env = Env {
        pool,
        cluster: cluster.clone(),
        watch: cluster.clone(),
        layout,
        router,
        ws,
        jobs: std::sync::atomic::AtomicU32::new(0),
    };
    write(&env, "seed").await;
    settle(&env).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let before = cluster.node_loads();
    for i in 0..20 {
        write(&env, &format!("burst-{i}")).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let delta = cluster.node_loads().saturating_sub(before);
    assert!(
        delta < 10,
        "H16: position sweeps caused {delta} node_loads (want < 10)"
    );
}

/// One test: the scenarios stop and pause shared containers, so they run in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn monitor_live() {
    let _guard = serial().lock().await;
    let env = build_env().await;
    let monitor = Monitor::start(env.watch.clone(), "monitor-a")
        .await
        .expect("monitor");
    wait_for("monitor holds the lease", Duration::from_secs(5), || async {
        monitor.holds()
    })
    .await;
    health(&env).await;
    monitor_states(&env).await;
    suspect(&env).await;
    sweep(&env).await;
    let monitor = one_monitor(&env, monitor).await;
    monitor.shutdown().await;
    down_skips(&env).await;
    red(&env).await;
}

async fn build_env() -> Env {
    let world = world();
    let ws = format!("mon{}", std::process::id());
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    ensure_wiki(&world.pg, &ws, 2, 1).await.expect("wiki");
    let cluster = Cluster::connect(&world.pg, layout_config())
        .await
        .expect("cluster");
    let watch = Cluster::connect(&world.pg, config())
        .await
        .expect("monitor cluster");
    let layout = open_writer(&cluster, &ws, "venus-graph")
        .await
        .expect("open")
        .expect("lease");
    let router = Router::start(cluster.clone()).await.expect("router");
    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let env = Env {
        pool,
        cluster,
        watch,
        layout,
        router,
        ws,
        jobs: std::sync::atomic::AtomicU32::new(0),
    };
    write(&env, "seed").await;
    env
}

/// The layout's own probe waits an hour between rounds. A node change wakes
/// it at once (the monitor writes `up`), so recovery still runs, but nothing
/// but the monitor marks a copy `lagging` for a node that stopped answering.
fn layout_config() -> Config {
    let mut config = config();
    config.probe = Duration::from_secs(3600);
    config
}

fn config() -> Config {
    let mut config = Config::from_env();
    config.lease = LEASE;
    config.renew = Duration::from_secs(3);
    config.probe = PROBE;
    config.down = DOWN;
    config.sweep = SWEEP;
    config.map_reload = Duration::from_secs(2);
    config.retain_log = false;
    config.verify = Duration::ZERO;
    config
}

/// Health: green with every node up and every copy in sync.
async fn health(env: &Env) {
    settle(env).await;
    wait_health(env, "search", Health::Green, Duration::from_secs(20)).await;
    wait_health(env, "graph", Health::Green, Duration::from_secs(5)).await;
}

/// Monitor: stop :28732. `suspect` after about three probes, `down` after
/// `REPL_DOWN_MS`, and its copies `lagging`. Health is yellow. Start it: `up`,
/// then its copies catch up and are `in_sync`; health is green again.
async fn monitor_states(env: &Env) {
    assert_eq!(node_state(env, NODE).await, "up", "Monitor start");
    let stopped = stop(&[SERVICE]);
    let at = Instant::now();
    wait_node(env, NODE, "suspect", Duration::from_secs(10)).await;
    let suspect_at = at.elapsed();
    assert!(
        suspect_at >= PROBE * 2,
        "Monitor: suspect after {suspect_at:?}, before three missed probes"
    );
    // T1: until the monitor writes `down`, nothing marks the copies: the
    // layout's own probe is off and nothing is written. So `lagging` after it
    // is the writer's reaction to `down`.
    let deadline = Instant::now() + DOWN + Duration::from_secs(10);
    loop {
        let state = node_state(env, NODE).await;
        if state == "down" {
            break;
        }
        assert_eq!(state, "suspect", "Monitor: {state} before down");
        let copies = copy_states(env, NODE).await;
        assert!(
            copies.iter().all(|copy| copy == "in_sync"),
            "Monitor: copies moved before down: {copies:?}"
        );
        assert!(Instant::now() < deadline, "Monitor: never down");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let down_at = at.elapsed();
    assert!(
        down_at >= DOWN - PROBE,
        "Monitor: down after {down_at:?}, before REPL_DOWN_MS"
    );
    wait_for("Monitor: copies lagging", Duration::from_secs(5), || async {
        copy_states(env, NODE).await.iter().all(|state| state == "lagging")
    })
    .await;
    assert!(
        env.layout.down_for(NODE).is_some(),
        "Monitor: the replacement delay did not start"
    );
    wait_health(env, "search", Health::Yellow, Duration::from_secs(5)).await;
    // Down skips, with the node gone: writes still ack on :28731.
    write(env, "while-down").await;
    drop(stopped);
    wait_port(28732);
    wait_node(env, NODE, "up", Duration::from_secs(20)).await;
    assert!(env.layout.down_for(NODE).is_none(), "Monitor: still down");
    wait_for("Monitor: copies in_sync", Duration::from_secs(30), || async {
        copy_states(env, NODE).await.iter().all(|state| state == "in_sync")
    })
    .await;
    wait_health(env, "search", Health::Green, Duration::from_secs(10)).await;
}

/// Suspect: pause :28732 for 5 s. It goes `suspect`, never `down`. Its copies
/// stay `in_sync` (the layout's own probe is off and nothing is written), so
/// the reads that go to :28731 prove the router's preference for copies off
/// `suspect` nodes (T2). No copy moves.
async fn suspect(env: &Env) {
    let homes = homes(env).await;
    let shards: Vec<String> = (0..2)
        .map(|shard| shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard))
        .collect();
    let paused = pause(&[SERVICE]);
    let at = Instant::now();
    let mut seen = BTreeSet::new();
    let mut read = false;
    while at.elapsed() < Duration::from_secs(5) {
        let state = node_state(env, NODE).await;
        if state == "suspect" && !read {
            let copies = copy_states(env, NODE).await;
            assert!(
                copies.iter().all(|copy| copy == "in_sync"),
                "Suspect: copies moved: {copies:?}"
            );
            // The router reloads on the monitor's notice; wait for it.
            wait_for("Suspect: router left :28732", Duration::from_secs(3), || async {
                let mut only = true;
                for set in &shards {
                    only &= env.router.candidate_nodes(set).await == vec!["1".to_string()];
                }
                only
            })
            .await;
            let before = env.router.node_hits().await.get(NODE).copied().unwrap_or(0);
            for set in &shards {
                for _ in 0..10 {
                    env.router
                        .read_set(set, "SELECT applied_lsn FROM _repl:state", None, None, Duration::from_secs(2))
                        .await
                        .expect("Suspect read");
                }
            }
            let out = search(&env.router, Some(&env.layout), &env.ws, SHARED, 10, 0, None, None, None)
                .await
                .expect("Suspect search");
            assert!(out.partial.is_empty(), "Suspect: partial {:?}", out.partial);
            assert!(!out.hits.is_empty(), "Suspect: no hits");
            let after = env.router.node_hits().await.get(NODE).copied().unwrap_or(0);
            assert_eq!(before, after, "Suspect: a read went to the suspect node");
            read = true;
        }
        seen.insert(state);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(paused);
    assert!(seen.contains("suspect"), "Suspect: states {seen:?}");
    assert!(!seen.contains("down"), "Suspect: states {seen:?}");
    assert!(read, "Suspect: no read while suspect");
    wait_node(env, NODE, "up", Duration::from_secs(10)).await;
    assert_eq!(homes, self::homes(env).await, "Suspect: a copy moved");
    assert!(
        copy_states(env, NODE).await.iter().all(|state| state == "in_sync"),
        "Suspect: copies left in_sync"
    );
}

/// Sweep: a copy not written since the last sweep has `repl_copy.applied_lsn`
/// refreshed from its own `_repl:state`.
async fn sweep(env: &Env) {
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, 0);
    let truth = copy_position(env, &set, "1").await;
    assert!(truth > 0, "Sweep: nothing applied on shard 0");
    sqlx::query("UPDATE repl_copy SET applied_lsn = 0 WHERE set_id = $1 AND node_id = '1'")
        .bind(&set)
        .execute(&env.pool)
        .await
        .expect("Sweep reset");
    wait_for("Sweep: applied_lsn refreshed", SWEEP * 3 + PROBE * 2, || async {
        stored_position(env, &set, "1").await == truth
    })
    .await;
}

/// One monitor: a second monitor does not probe while the first holds the
/// lease. The first stops; the second takes the lease within one lease and
/// keeps probing.
async fn one_monitor(env: &Env, first: Monitor) -> Monitor {
    let second = Monitor::start(env.watch.clone(), "monitor-b")
        .await
        .expect("second monitor");
    tokio::time::sleep(PROBE * 3).await;
    assert!(first.holds(), "One monitor: the first lost the lease");
    assert!(!second.holds(), "One monitor: two monitors hold the lease");
    assert_eq!(second.probes(), 0, "One monitor: the second probed");
    drop(first);
    let at = Instant::now();
    wait_for("One monitor: takeover", LEASE + PROBE * 2, || async { second.holds() }).await;
    assert!(at.elapsed() <= LEASE + PROBE * 2, "One monitor: took {:?}", at.elapsed());
    let probes = second.probes();
    tokio::time::sleep(PROBE * 3).await;
    assert!(second.probes() > probes, "One monitor: the second stopped probing");
    second
}

/// Down skips: while :28732 is `down` (written as a monitor would, with the
/// node still answering), writes ack on :28731 and nothing reaches :28732.
/// Back to `up`, its copies catch up.
async fn down_skips(env: &Env) {
    let before = node_positions(env, NODE).await;
    sqlx::query("UPDATE repl_node SET state = 'down', state_at = now() WHERE node_id = $1")
        .bind(NODE)
        .execute(&env.pool)
        .await
        .expect("Down skips: mark down");
    wait_for("Down skips: copies lagging", Duration::from_secs(5), || async {
        copy_states(env, NODE).await.iter().all(|state| state == "lagging")
    })
    .await;
    write(env, "skip-1").await;
    write(env, "skip-2").await;
    // Several probe ticks: the layout's own probe reaches the node, and still
    // does not catch its copies up.
    tokio::time::sleep(PROBE * 4).await;
    assert_eq!(
        before,
        node_positions(env, NODE).await,
        "Down skips: entries reached :28732"
    );
    assert!(
        copy_states(env, NODE).await.iter().all(|state| state == "lagging"),
        "Down skips: copies left lagging"
    );
    sqlx::query("UPDATE repl_node SET state = 'up', state_at = now() WHERE node_id = $1")
        .bind(NODE)
        .execute(&env.pool)
        .await
        .expect("Down skips: mark up");
    wait_for("Down skips: copies in_sync", Duration::from_secs(30), || async {
        copy_states(env, NODE).await.iter().all(|state| state == "in_sync")
    })
    .await;
    assert_ne!(before, node_positions(env, NODE).await, "Down skips: no catch-up");
}

/// Health: red for search with both search nodes down, the graph still green.
/// Green again after restart.
async fn red(env: &Env) {
    let monitor = Monitor::start(env.watch.clone(), "monitor-c")
        .await
        .expect("monitor");
    wait_for("Health: monitor", LEASE + PROBE * 2, || async { monitor.holds() }).await;
    settle(env).await;
    let stopped = stop(&["surreal-search-0", SERVICE]);
    wait_node(env, "1", "down", DOWN + Duration::from_secs(10)).await;
    wait_node(env, NODE, "down", Duration::from_secs(5)).await;
    wait_health(env, "search", Health::Red, Duration::from_secs(5)).await;
    wait_health(env, "graph", Health::Green, Duration::from_secs(5)).await;
    drop(stopped);
    wait_port(28731);
    wait_port(28732);
    wait_node(env, "1", "up", Duration::from_secs(20)).await;
    wait_node(env, NODE, "up", Duration::from_secs(20)).await;
    wait_health(env, "search", Health::Green, Duration::from_secs(40)).await;
    monitor.shutdown().await;
}

async fn write(env: &Env, tag: &str) {
    let n = env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let docs = [
        doc(&format!("mona{n}"), &format!("{SHARED} {tag}")),
        doc(&format!("monb{n}"), &format!("{SHARED} {tag}")),
    ];
    project(&env.layout, &format!("job-{tag}-{n}"), &docs)
        .await
        .unwrap_or_else(|err| panic!("write {tag}: {err:#}"));
}

fn doc(doc_id: &str, body: &str) -> Doc {
    Doc {
        doc_id: doc_id.to_string(),
        git_path: format!("docs/{doc_id}.md"),
        title: format!("Title {doc_id}"),
        indexed_sha: "sha".to_string(),
        heading: "Heading".to_string(),
        body: body.to_string(),
        extra_headings: Vec::new(),
        mention: MENTION.to_string(),
        remove: false,
    }
}

async fn settle(env: &Env) {
    for shard in 0..2 {
        let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard);
        let _ = env.layout.catch_up(&set).await;
    }
    let _ = env.layout.catch_up(&commit_set_id(&env.ws)).await;
}

async fn wait_for<F, Fut>(what: &str, within: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + within;
    loop {
        if check().await {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: not within {within:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_health(env: &Env, pool: &str, want: Health, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let health = env.cluster.pool_health(pool).await.expect("health");
        if health == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Health {pool}: {health:?}, want {want:?}; {:?}",
            copy_rows(env).await
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_node(env: &Env, node: &str, want: &str, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let state = node_state(env, node).await;
        if state == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "node {node}: {state}, want {want} within {within:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn node_state(env: &Env, node: &str) -> String {
    sqlx::query_scalar("SELECT state FROM repl_node WHERE node_id = $1")
        .bind(node)
        .fetch_one(&env.pool)
        .await
        .expect("node state")
}

async fn copy_states(env: &Env, node: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM repl_copy WHERE node_id = $1 AND set_id LIKE $2 ORDER BY set_id")
        .bind(node)
        .bind(format!("%{}%", db_id(&env.ws)))
        .fetch_all(&env.pool)
        .await
        .expect("copy states")
}

async fn copy_rows(env: &Env) -> Vec<String> {
    sqlx::query_as::<_, (String, String, String)>(
        "SELECT c.set_id, c.node_id, c.state || '/' || n.state
           FROM repl_copy c JOIN repl_node n ON n.node_id = c.node_id ORDER BY 1, 2",
    )
    .fetch_all(&env.pool)
    .await
    .expect("copy rows")
    .into_iter()
    .map(|(set, node, state)| format!("{set}:{node}:{state}"))
    .collect()
}

async fn homes(env: &Env) -> Vec<(String, String)> {
    sqlx::query_as("SELECT set_id, node_id FROM repl_copy ORDER BY 1, 2")
        .fetch_all(&env.pool)
        .await
        .expect("homes")
}

async fn stored_position(env: &Env, set: &str, node: &str) -> i64 {
    sqlx::query_scalar("SELECT applied_lsn FROM repl_copy WHERE set_id = $1 AND node_id = $2")
        .bind(set)
        .bind(node)
        .fetch_one(&env.pool)
        .await
        .expect("stored position")
}

/// `applied_lsn` in the copy's own `_repl:state`.
async fn copy_position(env: &Env, set: &str, node: &str) -> i64 {
    let (namespace, database): (String, String) = sqlx::query_as(
        "SELECT s.namespace, COALESCE(c.database, s.database)
           FROM repl_copy c JOIN repl_set s ON s.set_id = c.set_id
          WHERE c.set_id = $1 AND c.node_id = $2",
    )
    .bind(set)
    .bind(node)
    .fetch_one(&env.pool)
    .await
    .expect("copy database");
    let port = 28730 + node.parse::<u16>().expect("node id");
    let out = sql(
        port,
        &format!("USE NS `{namespace}` DB `{database}`; SELECT VALUE applied_lsn FROM _repl:state;"),
    );
    let value: serde_json::Value = serde_json::from_str(&out).expect("sql json");
    value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_else(|| panic!("copy position {set} {node}: {out}"))
}

/// Each shard copy's own position on `node`.
async fn node_positions(env: &Env, node: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for shard in 0..2 {
        let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard);
        out.push(copy_position(env, &set, node).await);
    }
    out
}

async fn wait_sql(pg: &str) {
    for _ in 0..40 {
        if let Ok(pool) = sqlx::PgPool::connect(pg).await {
            if sqlx::query_scalar::<_, i32>("SELECT 1")
                .fetch_one(&pool)
                .await
                .is_ok()
            {
                pool.close().await;
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("postgres pool {pg}");
}

struct World {
    pg: String,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        for name in [
            "venus-surreal-graph",
            "venus-surreal-search-0",
            "venus-surreal-search-1",
        ] {
            let listed = docker(&["ps", "-aq", "--filter", &format!("name={name}")]);
            for id in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
                let _ = docker(&["unpause", id]);
                let _ = docker(&["start", id]);
                wait_healthy(id);
            }
        }
        graph_up(&["surreal-graph", "surreal-search-0", "surreal-search-1"]);
        for port in [28730_u16, 28731, 28732] {
            wait_port(port);
        }
        let name = format!("venus-monitor-pg-{}", std::process::id());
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
        let host_port = published_port(&mapped.stdout);
        wait_pg(&name);
        *PG_NAME.lock().unwrap_or_else(|err| err.into_inner()) = name;
        unsafe {
            atexit(remove_pg);
        }
        World {
            pg: format!("postgres://venus:venus@127.0.0.1:{host_port}/venus?sslmode=disable"),
        }
    })
}

fn published_port(stdout: &[u8]) -> u16 {
    String::from_utf8_lossy(stdout)
        .lines()
        .find_map(|line| line.trim().rsplit(':').next()?.parse().ok())
        .unwrap_or_else(|| panic!("port map {}", String::from_utf8_lossy(stdout)))
}

fn sql(port: u16, body: &str) -> String {
    let url = format!("http://127.0.0.1:{port}/sql");
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "30",
            "-u",
            "venus:venus",
            "-H",
            "Accept: application/json",
            "-H",
            "Content-Type: text/plain",
            "--data-binary",
            body,
            &url,
        ])
        .output()
        .unwrap_or_else(|err| panic!("curl {url}: {err}"));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "sql :{port} failed: {}\n{text}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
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

struct Stopped(Vec<String>);
impl Drop for Stopped {
    fn drop(&mut self) {
        for id in &self.0 {
            let _ = docker(&["start", id]);
        }
    }
}

fn stop(services: &[&str]) -> Stopped {
    let ids: Vec<String> = services.iter().map(|service| service_id(service)).collect();
    for id in &ids {
        let out = docker(&["stop", id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Stopped(ids)
}

fn graph_up(services: &[&str]) {
    let mut args = vec![
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "300",
    ];
    args.extend_from_slice(services);
    for attempt in 1..=5 {
        for service in services {
            wait_healthy(&format!("venus-{service}-1"));
        }
        let out = docker(&args);
        if out.status.success() {
            return;
        }
        assert!(
            attempt < 5,
            "docker {}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        thread::sleep(Duration::from_secs(2));
    }
}

fn wait_healthy(id: &str) {
    for _ in 0..60 {
        let out = docker(&[
            "inspect",
            "-f",
            "{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{end}}",
            id,
        ]);
        if String::from_utf8_lossy(&out.stdout).trim() != "true unhealthy" {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn wait_port(port: u16) {
    for _ in 0..240 {
        if surreal_on(port) {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
    panic!(":{port} did not become healthy");
}

fn surreal_on(port: u16) -> bool {
    let Ok(out) = Command::new("curl")
        .args([
            "-sI",
            "--max-time",
            "2",
            &format!("http://127.0.0.1:{port}/health"),
        ])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    text.contains("200") && !text.contains("nginx")
}

fn wait_pg(name: &str) {
    for _ in 0..60 {
        if docker(&["exec", name, "pg_isready", "-U", "venus", "-d", "venus"])
            .status
            .success()
        {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
    panic!("postgres did not become ready");
}

fn service_id(service: &str) -> String {
    let out = docker(&["compose", "ps", "-q", service]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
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

static PG_NAME: Mutex<String> = Mutex::new(String::new());

unsafe extern "C" {
    fn atexit(cb: extern "C" fn()) -> i32;
}

extern "C" fn remove_pg() {
    let Ok(name) = PG_NAME.lock() else { return };
    if !name.is_empty() {
        let _ = Command::new("docker")
            .args(["rm", "-f", name.as_str()])
            .output();
    }
}

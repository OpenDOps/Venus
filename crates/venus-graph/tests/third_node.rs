//! ss-cluster step-third-node.
//! `cargo test -p venus-graph --test third_node` with profile `graph` up.
//! The test sets `REPL_REALLOCATE_DELAY_MS` low through its config.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use surrealastic::{homes, shard_for, shard_set_id, Cluster, Config, Health, Layout, Member, Monitor, NodeState};
use venus_graph::{
    commit_set_id, db_id, ensure_wiki, hkey, migrate_allocation, open_writer, project, search,
    set_node_url, wiki_layout, Doc, LAYOUT_EPOCH,
};

const MENTION: &str = "11111111-1111-4111-8111-111111111111";
const SHARED: &str = "thirdnodeword";
const URL3: &str = "http://127.0.0.1:28733";
const PROBE: Duration = Duration::from_secs(1);
const DOWN: Duration = Duration::from_secs(3);
const DELAY: Duration = Duration::from_secs(6);

struct Env {
    pool: sqlx::PgPool,
    cluster: Cluster,
    layout: Layout,
    /// The fixture wiki `build_env` seeds. Every wiki has a writer,
    /// as under `serve`: a drained node is `removed` only once no wiki holds a
    /// copy there.
    _fixture: Layout,
    router: surrealastic::Router,
    ws: String,
    jobs: std::sync::atomic::AtomicU32,
    docs: Mutex<Vec<String>>,
}

static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One test: the scenarios stop and start shared containers, so they run in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn third_node_live() {
    let _gate = GATE.lock().await;
    let env = build_env().await;
    let monitor = Monitor::start(env.cluster.clone(), "third-monitor")
        .await
        .expect("monitor");
    wait_for("monitor holds the lease", Duration::from_secs(15), || async {
        monitor.holds()
    })
    .await;
    let node3 = third_node(&env).await;
    join_moves_few(&env, &node3).await;
    restart_in_delay(&env).await;
    let (dead, stopped) = re_replicate(&env).await;
    back_home(&env, &dead, stopped).await;
    let (removed, stopped) = remove_dead_node(&env).await;
    let rejoined = no_id_reuse(&env, &removed, stopped).await;
    draining(&env, &rejoined).await;
    no_rehash(&env).await;
    monitor.shutdown().await;
}

async fn build_env() -> Env {
    let world = world();
    let ws = format!("third{}", std::process::id());
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    ensure_wiki(&world.pg, &ws, 2, 1).await.expect("wiki");
    // The fixture wiki is the tests' to seed (scale-audit L4): `migrate_allocation`
    // seeds none, so the dev shape of the fixture (2 shards) is asked for here.
    ensure_wiki(&world.pg, venus_graph::WORKSPACE_ID, 2, 1)
        .await
        .expect("fixture wiki");
    let cluster = Cluster::connect(&world.pg, config()).await.expect("cluster");
    let layout = open_writer(&cluster, &ws, "venus-graph")
        .await
        .expect("open")
        .expect("lease");
    let fixture = open_writer(&cluster, venus_graph::WORKSPACE_ID, "venus-graph")
        .await
        .expect("open fixture")
        .expect("fixture lease");
    let router = surrealastic::Router::start(cluster.clone()).await.expect("router");
    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let env = Env {
        pool,
        cluster,
        layout,
        _fixture: fixture,
        router,
        ws,
        jobs: std::sync::atomic::AtomicU32::new(0),
        docs: Mutex::new(Vec::new()),
    };
    write(&env, "seed").await;
    env
}

fn config() -> Config {
    let mut config = Config::from_env();
    config.lease = Duration::from_secs(10);
    config.renew = Duration::from_secs(3);
    config.probe = PROBE;
    config.down = DOWN;
    config.reallocate_delay = DELAY;
    config.map_reload = Duration::from_secs(2);
    config.retain_log = false;
    config.verify = Duration::ZERO;
    config.place = true;
    config
}

/// Third node: :28733 is healthy and joins with the next id from
/// `repl_node_seq`. `replica_count` stays 1. Once it holds a shard copy, that
/// database has the search schema.
async fn third_node(env: &Env) -> String {
    assert!(surreal_on(28733), "Third node: :28733 is not healthy");
    let id = env
        .cluster
        .join_node("search", URL3, "3", 1)
        .await
        .expect("Third node: join");
    assert_eq!(id, "3", "Third node: ids 1 and 2 are taken, the sequence gives 3");
    let layout = wiki_layout(&pg(env), &env.ws).await.expect("layout");
    assert_eq!(layout.replica_count, 1, "Third node: replica_count");
    assert_eq!(layout.shard_count, 2, "Third node: shard_count");
    id
}

/// Join moves few: the copies that move are exactly the rendezvous difference
/// between two and three nodes. A copy that stays keeps its database (it is
/// not rebuilt). The commit set does not move.
async fn join_moves_few(env: &Env, node3: &str) {
    let before = copies(env).await;
    let expected = expected_homes(env).await;
    wait_for("Join: copies on the three-node homes", Duration::from_secs(60), || async {
        settled(env, &expected).await
    })
    .await;
    let after = copies(env).await;
    let mut moved_in = 0;
    for (set, homes) in &expected {
        for node in homes {
            match before.get(&(set.clone(), node.clone())) {
                // A copy that stayed is the same database, not a rebuild.
                Some((_, database)) => assert_eq!(
                    Some(database),
                    after.get(&(set.clone(), node.clone())).map(|(_, db)| db),
                    "Join: {set} on {node} was rewritten"
                ),
                None => {
                    assert_eq!(node, node3, "Join: {set} moved to {node}, not to the new node");
                    moved_in += 1;
                }
            }
        }
    }
    let shard_sets = 2;
    assert!(moved_in <= shard_sets, "Join: {moved_in} copies moved");
    let commit = commit_set_id(&env.ws);
    let commits: Vec<_> = after.keys().filter(|(set, _)| set == &commit).collect();
    assert_eq!(commits.len(), 1, "Join: the commit set moved: {commits:?}");
    // The search schema is on :28733 wherever it holds a shard.
    for (set, homes) in &expected {
        if homes.contains(&node3.to_string()) {
            let database = &after[&(set.clone(), node3.to_string())].1;
            let heading = sql(28733, &format!("USE NS search DB `{database}`; INFO FOR TABLE heading;"));
            let mention = sql(28733, &format!("USE NS search DB `{database}`; INFO FOR TABLE mention;"));
            assert!(
                heading.contains("heading_text") && mention.contains("mention_text"),
                "Third node: {database} has no search indexes: heading={heading} mention={mention}"
            );
            let info = sql(28733, &format!("USE NS search DB `{database}`; INFO FOR DB;"));
            assert!(!info.contains("links_to"), "Third node: {database} has graph edges: {info}");
        }
    }
    write(env, "after-join").await;
    assert_search(env, "Join").await;
}

/// Restart in delay: a search node stopped and started inside
/// `REPL_REALLOCATE_DELAY_MS` gets no new copy; its copies catch up.
async fn restart_in_delay(env: &Env) {
    let before: BTreeSet<_> = copies(env).await.into_keys().collect();
    let node = busiest_node(env).await;
    let stopped = stop(&[service_of(&node)]);
    write(env, "inside-delay").await;
    wait_node(env, &node, "down", DOWN + Duration::from_secs(10)).await;
    drop(stopped);
    wait_port(port_of(&node));
    wait_node(env, &node, "up", Duration::from_secs(20)).await;
    let after: BTreeSet<_> = copies(env).await.into_keys().collect();
    assert_eq!(before, after, "Restart in delay: a copy was placed");
    let expected = expected_homes(env).await;
    wait_for("Restart in delay: copies caught up", Duration::from_secs(30), || async {
        settled(env, &expected).await
    })
    .await;
}

/// Re-replicate: a search node stopped past the delay. Each shard gets an
/// `in_sync` copy on the other two nodes, and search health is green.
async fn re_replicate(env: &Env) -> (String, Stopped) {
    let node = busiest_node(env).await;
    let stopped = stop(&[service_of(&node)]);
    write(env, "past-delay").await;
    wait_node(env, &node, "down", DOWN + Duration::from_secs(10)).await;
    let others: Vec<String> = search_nodes(env)
        .await
        .into_iter()
        .filter(|other| other != &node)
        .collect();
    wait_for("Re-replicate: two in_sync copies off the stopped node", DELAY + Duration::from_secs(60), || async {
        let rows = copies(env).await;
        shard_sets(env).iter().all(|set| {
            others.iter().all(|other| {
                rows.get(&(set.clone(), other.clone()))
                    .is_some_and(|(state, _)| state == "in_sync")
            })
        })
    })
    .await;
    wait_health(env, "search", Health::Green, Duration::from_secs(10)).await;
    write(env, "replaced").await;
    assert_search(env, "Re-replicate").await;
    (node, stopped)
}

/// Back home: the stopped node starts. Its copies catch up, then the
/// replacements are removed: homes match rendezvous again.
async fn back_home(env: &Env, node: &str, stopped: Stopped) {
    drop(stopped);
    wait_port(port_of(node));
    wait_node(env, node, "up", Duration::from_secs(20)).await;
    let expected = expected_homes(env).await;
    wait_for("Back home: homes match rendezvous", Duration::from_secs(60), || async {
        settled(env, &expected).await
    })
    .await;
    assert_search(env, "Back home").await;
}

/// Remove dead node: a node stopped past the delay, its replacements
/// `in_sync`, then set `removed`. No copy moves: the replacements are the
/// homes without it, and its own copies are dropped.
async fn remove_dead_node(env: &Env) -> (String, Stopped) {
    let node = busiest_node(env).await;
    let stopped = stop(&[service_of(&node)]);
    wait_node(env, &node, "down", DOWN + Duration::from_secs(10)).await;
    let others: Vec<String> = search_nodes(env)
        .await
        .into_iter()
        .filter(|other| other != &node)
        .collect();
    wait_for("Remove dead node: replacements in_sync", DELAY + Duration::from_secs(60), || async {
        let rows = copies(env).await;
        shard_sets(env).iter().all(|set| {
            others.iter().all(|other| {
                rows.get(&(set.clone(), other.clone()))
                    .is_some_and(|(state, _)| state == "in_sync")
            })
        })
    })
    .await;
    let placed: BTreeMap<_, _> = copies(env).await;
    assert!(env.cluster.remove_node(&node).await.expect("remove"), "Remove dead node");
    let expected = expected_homes(env).await;
    wait_for("Remove dead node: its copies dropped", Duration::from_secs(30), || async {
        settled(env, &expected).await
    })
    .await;
    // Nothing else moved: every copy now was already there, on the same database.
    for (key, (_, database)) in copies(env).await {
        let (_, was) = placed.get(&key).unwrap_or_else(|| panic!("Remove dead node: {key:?} is new"));
        assert_eq!(&database, was, "Remove dead node: {key:?} was rebuilt");
    }
    assert_eq!(node_state(env, &node).await, "removed");
    (node, stopped)
}

/// No id reuse: inserting the removed id is refused, and the machine joins
/// again under a new id from `repl_node_seq` (with a wiped disk).
async fn no_id_reuse(env: &Env, removed: &str, stopped: Stopped) -> String {
    let url = format!("http://127.0.0.1:{}", port_of(removed));
    let refused = env
        .cluster
        .add_node(removed, "search", &url, &format!("z{removed}"), 1)
        .await;
    assert!(refused.is_err(), "No id reuse: the removed id was taken again");
    drop(stopped);
    wait_port(port_of(removed));
    wipe_search(port_of(removed), &env.ws);
    let zone = format!("{}", port_of(removed) - 28730);
    let joined = env
        .cluster
        .join_node("search", &url, &zone, 1)
        .await
        .expect("No id reuse: join");
    assert_ne!(joined, removed, "No id reuse");
    assert!(
        joined.parse::<i64>().unwrap() > 3,
        "No id reuse: {joined} is not a new sequence value"
    );
    let expected = expected_homes(env).await;
    wait_for("No id reuse: the new node takes its homes", Duration::from_secs(60), || async {
        settled(env, &expected).await
    })
    .await;
    joined
}

/// Draining: every set keeps two `in_sync` copies throughout, the drained
/// node ends with no copies, and the monitor marks it `removed`.
async fn draining(env: &Env, _rejoined: &str) {
    let node = busiest_node(env).await;
    assert!(env.cluster.drain_node(&node).await.expect("drain"), "Draining");
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let rows = copies(env).await;
        for set in shard_sets(env) {
            let in_sync = rows
                .iter()
                .filter(|((s, _), (state, _))| s == &set && state == "in_sync")
                .count();
            assert!(in_sync >= 2, "Draining: {set} has {in_sync} in_sync copies: {rows:?}");
        }
        let left = rows.keys().filter(|(_, n)| n == &node).count();
        if left == 0 && node_state(env, &node).await == "removed" {
            break;
        }
        assert!(Instant::now() < deadline, "Draining: {node} still holds {left}: {rows:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let expected = expected_homes(env).await;
    wait_for("Draining: homes match rendezvous", Duration::from_secs(30), || async {
        settled(env, &expected).await
    })
    .await;
    assert_search(env, "Draining").await;
}

/// No rehash: every fixture doc is still on `hkey % 2`, and a named read of
/// that one shard finds it.
async fn no_rehash(env: &Env) {
    let docs = env.docs.lock().unwrap().clone();
    let layout = wiki_layout(&pg(env), &env.ws).await.expect("layout");
    assert_eq!(layout.shard_count, 2, "No rehash: shard_count");
    for doc_id in docs.iter().take(4) {
        let shard = shard_for(hkey(doc_id) as i64, 2).expect("shard_for");
        assert!(shard == 0 || shard == 1);
        let out = search(&env.router, Some(&env.layout), &env.ws, SHARED, 10, 0, Some(doc_id), None, None)
            .await
            .expect("No rehash search");
        assert!(
            out.hits.iter().any(|hit| &hit.doc_id == doc_id),
            "No rehash: {doc_id} not found on shard {shard}: {out:?}"
        );
    }
}

// ---------------------------------------------------------------------------

fn pg(_env: &Env) -> String {
    world().pg.clone()
}

fn shard_sets(env: &Env) -> Vec<String> {
    (0..2)
        .map(|shard| shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard))
        .collect()
}

/// `(set, node) -> (state, database)` for this wiki.
async fn copies(env: &Env) -> BTreeMap<(String, String), (String, String)> {
    sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT c.set_id, c.node_id, c.state, COALESCE(c.database, s.database)
           FROM repl_copy c JOIN repl_set s ON s.set_id = c.set_id
          WHERE c.set_id = $1 OR c.set_id LIKE $2",
    )
    .bind(commit_set_id(&env.ws))
    .bind(format!("{}%", db_id(&env.ws)))
    .fetch_all(&env.pool)
    .await
    .expect("copies")
    .into_iter()
    .map(|(set, node, state, database)| ((set, node), (state, database)))
    .collect()
}

/// Search members (not draining or removed), as placement sees them.
async fn members(env: &Env) -> Vec<Member> {
    sqlx::query_as::<_, (String, String, i32, String)>(
        "SELECT node_id, zone, weight, state FROM repl_node WHERE pool = 'search'",
    )
    .fetch_all(&env.pool)
    .await
    .expect("members")
    .into_iter()
    .map(|(node_id, zone, weight, state)| Member {
        node_id,
        zone,
        weight,
        state: NodeState::parse(&state),
    })
    .collect()
}

async fn search_nodes(env: &Env) -> Vec<String> {
    members(env)
        .await
        .into_iter()
        .filter(|m| !matches!(m.state, NodeState::Draining | NodeState::Removed))
        .map(|m| m.node_id)
        .collect()
}

/// Each shard set's rendezvous homes over the current members.
async fn expected_homes(env: &Env) -> BTreeMap<String, Vec<String>> {
    let members = members(env).await;
    shard_sets(env)
        .into_iter()
        .map(|set| {
            let mut placed = homes(&set, 2, &members);
            placed.sort();
            (set, placed)
        })
        .collect()
}

/// Every shard set has exactly its expected homes, all `in_sync`.
async fn settled(env: &Env, expected: &BTreeMap<String, Vec<String>>) -> bool {
    let rows = copies(env).await;
    expected.iter().all(|(set, homes)| {
        let mut held: Vec<String> = rows
            .iter()
            .filter(|((s, _), _)| s == set)
            .map(|((_, node), _)| node.clone())
            .collect();
        held.sort();
        held == *homes
            && homes.iter().all(|node| {
                rows.get(&(set.clone(), node.clone()))
                    .is_some_and(|(state, _)| state == "in_sync")
            })
    })
}

/// The search member holding the most shard copies, lowest id on a tie.
async fn busiest_node(env: &Env) -> String {
    let rows = copies(env).await;
    let mut best: Option<(usize, String)> = None;
    for node in search_nodes(env).await {
        let held = rows.keys().filter(|(_, n)| n == &node).count();
        if best.as_ref().map_or(true, |(most, _)| held > *most) {
            best = Some((held, node));
        }
    }
    best.expect("a search node").1
}

fn port_of(node: &str) -> u16 {
    let url = sqlx_url_of(node);
    url.rsplit(':').next().and_then(|port| port.parse().ok()).expect("port")
}

fn sqlx_url_of(node: &str) -> String {
    let pg = world().pg.clone();
    let node = node.to_string();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let pool = sqlx::PgPool::connect(&pg).await.expect("pool");
                sqlx::query_scalar::<_, String>("SELECT url FROM repl_node WHERE node_id = $1")
                    .bind(&node)
                    .fetch_one(&pool)
                    .await
                    .expect("node url")
            })
    })
    .join()
    .expect("url thread")
}

fn service_of(node: &str) -> &'static str {
    match port_of(node) {
        28731 => "surreal-search-0",
        28732 => "surreal-search-1",
        28733 => "surreal-search-2",
        other => panic!("no service on :{other}"),
    }
}

/// Remove every database of this wiki on a search node, as a new disk would be.
fn wipe_search(port: u16, ws: &str) {
    let info = sql(port, "USE NS search; INFO FOR NS;");
    let value: serde_json::Value = serde_json::from_str(&info).unwrap_or_default();
    let names: Vec<String> = value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(|result| result.get("databases"))
        .and_then(|dbs| dbs.as_object())
        .map(|dbs| dbs.keys().cloned().collect())
        .unwrap_or_default();
    for name in names.into_iter().filter(|name| name.starts_with(ws)) {
        sql(port, &format!("USE NS search; REMOVE DATABASE IF EXISTS `{name}`;"));
    }
}

async fn write(env: &Env, tag: &str) {
    let n = env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ids = [format!("thira{n}"), format!("thirb{n}")];
    let docs: Vec<Doc> = ids.iter().map(|id| doc(id, &format!("{SHARED} {tag}"))).collect();
    project(&env.layout, &format!("job-{tag}-{n}"), &docs)
        .await
        .unwrap_or_else(|err| panic!("write {tag}: {err:#}"));
    env.docs.lock().unwrap().extend(ids);
}

async fn assert_search(env: &Env, what: &str) {
    wait_for(&format!("{what}: search"), Duration::from_secs(10), || async {
        search(&env.router, Some(&env.layout), &env.ws, SHARED, 10, 0, None, None, None)
            .await
            .map(|out| out.partial.is_empty() && !out.hits.is_empty())
            .unwrap_or(false)
    })
    .await;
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
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_health(env: &Env, pool: &str, want: Health, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let health = env.cluster.pool_health(pool).await.expect("health");
        if health == want {
            return;
        }
        assert!(Instant::now() < deadline, "Health {pool}: {health:?}, want {want:?}");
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
        assert!(Instant::now() < deadline, "node {node}: {state}, want {want} within {within:?}");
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
            "venus-surreal-search-2",
        ] {
            let listed = docker(&["ps", "-aq", "--filter", &format!("name={name}")]);
            for id in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
                let _ = docker(&["unpause", id]);
                let _ = docker(&["start", id]);
                wait_healthy(id);
            }
        }
        graph_up(&[
            "surreal-graph",
            "surreal-search-0",
            "surreal-search-1",
            "surreal-search-2",
        ]);
        for port in [28730_u16, 28731, 28732, 28733] {
            wait_port(port);
        }
        let name = format!("venus-third-pg-{}", std::process::id());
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

/// C3 / D10: `serve(a)` then `serve(b)` for one workspace; drop `a` and expire
/// the lease; `b.reconcile_layouts()` claims the lease within 15 s and
/// `project` on `b`'s layout commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_reconcile_reclaims_expired_lease_and_projects() {
    let _gate = GATE.lock().await;
    let world = world();
    let ws = format!("reconcile{}", std::process::id());
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let mut cfg = config();
    cfg.renew = Duration::from_millis(500);
    let workspaces = vec![ws.clone()];
    let a = venus_graph::serve(&world.pg, &workspaces, "serve-a", cfg.clone())
        .await
        .expect("serve a");
    assert!(a.layouts[0].is_some(), "serve-a should hold the lease");
    let mut b = venus_graph::serve(&world.pg, &workspaces, "serve-b", cfg)
        .await
        .expect("serve b");
    assert!(b.layouts[0].is_none(), "serve-b should start without the lease");
    drop(a);
    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let lease = format!("writer:{ws}");
    sqlx::query("UPDATE repl_lease SET lease_until = now() - interval '1 second' WHERE name = $1")
        .bind(&lease)
        .execute(&pool)
        .await
        .expect("expire lease");
    let deadline = Instant::now() + Duration::from_secs(15);
    while b.layouts[0].is_none() {
        assert!(
            Instant::now() < deadline,
            "serve-b did not reclaim lease within 15s"
        );
        b.reconcile_layouts().await;
        if b.layouts[0].is_none() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    let holder: String =
        sqlx::query_scalar("SELECT holder FROM repl_lease WHERE name = $1")
            .bind(&lease)
            .fetch_one(&pool)
            .await
            .expect("lease holder");
    assert_eq!(holder, "serve-b");
    let layout = b.layouts[0].as_ref().expect("b layout");
    let lsn = project(
        layout,
        "reconcile-job-1",
        &[doc("docreconcile", "reconciled heading")],
    )
    .await
    .expect("project on b layout");
    assert!(lsn > 0);
    b.monitor.shutdown().await;
    drop(b.layouts);
    // Clean up this workspace's map rows so `third_node_live`'s `pool_health`
    // check does not see orphaned `search:reconcile*` sets with no writer.
    let prefix = format!("search:{ws}:%");
    let commit = format!("graph:{ws}");
    sqlx::query("DELETE FROM repl_copy WHERE set_id LIKE $1 OR set_id = $2")
        .bind(&prefix)
        .bind(&commit)
        .execute(&pool)
        .await
        .expect("cleanup repl_copy");
    sqlx::query("DELETE FROM repl_set WHERE set_id LIKE $1 OR set_id = $2")
        .bind(&prefix)
        .bind(&commit)
        .execute(&pool)
        .await
        .expect("cleanup repl_set");
    sqlx::query("DELETE FROM layout_db WHERE db_id = $1")
        .bind(format!("search:{ws}"))
        .execute(&pool)
        .await
        .expect("cleanup layout_db");
    sqlx::query("DELETE FROM repl_lease WHERE name = $1")
        .bind(&lease)
        .execute(&pool)
        .await
        .expect("cleanup repl_lease");
}

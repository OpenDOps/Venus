//! ss-cluster step-schema.
//! Graph has no index: the graph database the layout creates on :28730 has
//! `links_to` and no full-text index.
//! Search has no graph: each shard database on :28731 and :28732 has the search
//! indexes and no `links_to`. Venus writes no DDL outside the `schema` hook.
//! Allocation: the fixture wiki lives in `layout_db`. A second migrate leaves it.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use surrealastic::{Cluster, Config};
use venus_graph::{
    accept_graph_schema, accept_search_schema, copy_pairs, ensure_wiki, graph_database,
    graph_surql, legacy_table_names, migrate_allocation, open_writer, search_surql,
    shard_database, wiki_layout, LAYOUT_EPOCH, WORKSPACE_ID,
};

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

/// `compose up --wait` fails at once on a container Docker still reports
/// `unhealthy` after an unpause, or whose name a removal from another test
/// binary still holds. Both clear within seconds.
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
            "docker {}\n{}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        thread::sleep(Duration::from_secs(2));
    }
}

/// Docker reports a container `unhealthy` while paused and until its next probe
/// after unpause. `compose up --wait` fails on that instead of waiting.
fn wait_healthy(id: &str) {
    for _ in 0..60 {
        let out = docker(&[
            "inspect",
            "-f",
            "{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{end}}",
            id,
        ]);
        let text = String::from_utf8_lossy(&out.stdout);
        if text.trim() != "true unhealthy" {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn live_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

fn assert_host_port_free(port: u16) {
    let out = docker(&["ps", "--format", "{{.Names}}\t{{.Ports}}"]);
    let text = String::from_utf8_lossy(&out.stdout);
    let needle = format!(":{port}->");
    let holders: Vec<_> = text
        .lines()
        .filter(|line| line.contains(&needle) && !line.starts_with("venus-surreal-"))
        .collect();
    assert!(
        holders.is_empty(),
        "host port {port} is already published:\n{}",
        holders.join("\n")
    );
}

struct GraphProfile;

impl GraphProfile {
    fn start() -> Self {
        for port in [28730u16, 28731, 28732] {
            assert_host_port_free(port);
        }
        graph_up(&["surreal-graph", "surreal-search-0", "surreal-search-1"]);
        Self
    }
}

impl Drop for GraphProfile {
    fn drop(&mut self) {
        let _ = docker(&[
            "compose",
            "--profile",
            "graph",
            "rm",
            "-sfv",
            "surreal-graph",
            "surreal-search-0",
            "surreal-search-1",
        ]);
    }
}

fn sql(port: u16, body: &str) -> String {
    let url = format!("http://127.0.0.1:{port}/sql");
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "20",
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

/// A wiki shaped like the fixture (2 shards, 1 replica), opened through the
/// layout twice. `ensure` creates the graph database and each shard copy's
/// database, and the `schema` hook applies their DDL. Venus writes none itself.
/// The second open must apply again cleanly.
struct Wiki {
    _pg: Pg,
    ws: String,
}

impl Wiki {
    fn open(tag: &str) -> Self {
        let pg = Pg::start(tag);
        let ws = format!("sch{tag}{}", std::process::id());
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async {
            migrate_allocation(&pg.url).await.expect("migrate");
            ensure_wiki(&pg.url, &ws, 2, 1).await.expect("wiki");
            let cluster = Cluster::connect(&pg.url, Config::from_env())
                .await
                .expect("cluster");
            for _ in 0..2 {
                let layout = open_writer(&cluster, &ws, "schema-test")
                    .await
                    .expect("open")
                    .expect("lease");
                drop(layout);
            }
        });
        Self { _pg: pg, ws }
    }

    fn shard_databases(&self) -> Vec<String> {
        (0..2)
            .map(|shard| shard_database(&self.ws, LAYOUT_EPOCH, shard))
            .collect()
    }
}

impl Drop for Wiki {
    fn drop(&mut self) {
        let _ = sql_quiet(
            28730,
            &format!("USE NS graph; REMOVE DATABASE IF EXISTS {};", graph_database(&self.ws)),
        );
        for database in self.shard_databases() {
            for port in [28731_u16, 28732] {
                let _ = sql_quiet(
                    port,
                    &format!("USE NS search; REMOVE DATABASE IF EXISTS {database};"),
                );
            }
        }
    }
}

fn sql_quiet(port: u16, body: &str) -> Option<String> {
    let out = Command::new("curl")
        .args([
            "-sS", "--max-time", "10", "-u", "venus:venus", "-H", "Accept: application/json",
            "-H", "Content-Type: text/plain", "--data-binary", body,
            &format!("http://127.0.0.1:{port}/sql"),
        ])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn graph_migrator_refuses_search_index() {
    let rejected = accept_graph_schema(
        "DEFINE INDEX heading_text ON heading FIELDS body SEARCH ANALYZER wiki BM25;",
    );
    assert_eq!(rejected, Err("graph schema refuses a SEARCH index"));
    let sql = graph_surql();
    assert!(sql.contains("DEFINE TABLE IF NOT EXISTS links_to "));
    assert!(sql.contains("search_sha"));
    assert!(sql.contains("search_error"));
    assert!(sql.contains("hkey"));
    accept_graph_schema(&sql).expect("shipped graph schema");
}

#[test]
fn search_migrator_omits_graph_edges() {
    assert_eq!(
        accept_search_schema("DEFINE TABLE links_to SCHEMAFULL;"),
        Err("search schema does not create links_to")
    );
    assert_eq!(
        accept_search_schema("DEFINE NAMESPACE graph;"),
        Err("search schema does not create namespace graph")
    );
    let sql = search_surql();
    assert!(sql.contains("heading_text"));
    assert!(sql.contains("mention_text"));
    assert!(!sql.contains("links_to"));
}

/// The graph database the layout created on :28730 has `links_to` and no
/// full-text index. A second open still applies.
#[test]
fn graph_has_no_index() {
    let _guard = live_lock();
    let _profile = GraphProfile::start();
    let wiki = Wiki::open("graph");
    let db = graph_database(&wiki.ws);
    let info = sql(28730, &format!("USE NS graph DB {db}; INFO FOR DB;"));
    assert!(
        info.contains("links_to"),
        "graph database missing links_to: {info}"
    );
    assert!(
        !info.contains("heading_text") && !info.contains("SEARCH ANALYZER"),
        "graph database has a full-text index: {info}"
    );
    let plan = sql(
        28730,
        &format!(
            "USE NS graph DB {db}; SELECT doc_id, norm FROM mention WHERE norm = 'x' LIMIT 20 EXPLAIN;"
        ),
    );
    assert!(
        plan.contains("Iterate Index") && plan.contains("mention_norm"),
        "exact norm lookup scans mention: {plan}"
    );
    let page = sql(28730, &format!("USE NS graph DB {db}; INFO FOR TABLE page;"));
    assert!(
        page.contains("search_sha") && page.contains("search_error"),
        "graph page missing search clocks: {page}"
    );
}

/// Every shard database the layout created on :28731 and :28732 has the search
/// indexes and no `links_to`. Neither node has namespace `graph`.
#[test]
fn search_has_no_graph() {
    let _guard = live_lock();
    let _profile = GraphProfile::start();
    let wiki = Wiki::open("search");
    for port in [28731u16, 28732] {
        for db in wiki.shard_databases() {
            let info = sql(port, &format!("USE NS search DB {db}; INFO FOR DB;"));
            assert!(
                !info.contains("links_to"),
                ":{port} {db} created links_to: {info}"
            );
            let heading = sql(port, &format!("USE NS search DB {db}; INFO FOR TABLE heading;"));
            let mention = sql(port, &format!("USE NS search DB {db}; INFO FOR TABLE mention;"));
            assert!(
                heading.contains("heading_text") && mention.contains("mention_text"),
                ":{port} {db} missing search indexes: heading={heading} mention={mention}"
            );
        }
        let root = sql(port, "INFO FOR ROOT;");
        assert!(
            !root.contains("graph:"),
            ":{port} created namespace graph: {root}"
        );
    }
}

struct Pg {
    name: String,
    url: String,
}

impl Pg {
    fn start(tag: &str) -> Self {
        let name = format!("venus-graph-schema-pg-{tag}");
        let _ = docker(&["rm", "-f", &name]);
        let out = docker(&[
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
            out.status.success(),
            "postgres: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mapped = docker(&["port", &name, "5432"]);
        let mapped = String::from_utf8_lossy(&mapped.stdout);
        let host_port = mapped
            .trim()
            .rsplit(':')
            .next()
            .expect("port")
            .parse::<u16>()
            .expect("port number");
        let url = format!("postgres://venus:venus@127.0.0.1:{host_port}/venus?sslmode=disable");
        for _ in 0..60 {
            let ready = docker(&[
                "exec", &name, "psql", "-U", "venus", "-d", "venus", "-c", "SELECT 1",
            ]);
            if ready.status.success() {
                return Self { name, url };
            }
            thread::sleep(Duration::from_millis(500));
        }
        panic!("postgres did not become ready");
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.name]);
    }
}

/// Fixture wiki in `layout_db`. A second migrate leaves that row in place.
#[test]
fn allocation() {
    let pg = Pg::start("alloc");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let (first, second, legacy, copies) = rt.block_on(async {
        migrate_allocation(&pg.url).await.expect("seed");
        let first = wiki_layout(&pg.url, WORKSPACE_ID).await.expect("layout");
        migrate_allocation(&pg.url).await.expect("seed again");
        let second = wiki_layout(&pg.url, WORKSPACE_ID).await.expect("layout");
        let legacy = legacy_table_names(&pg.url).await.expect("legacy");
        let copies = copy_pairs(&pg.url, WORKSPACE_ID).await.expect("copies");
        (first, second, legacy, copies)
    });
    assert_eq!(first, second, "a second migrate changes the layout");
    assert_eq!(first.shard_count, 2);
    assert_eq!(first.replica_count, 1);
    assert_eq!(first.shard_ack, 1);
    assert_eq!(first.search_sets, 2);
    assert_eq!(first.commit_copies, 1);
    assert!(legacy.is_empty(), "step 3 tables remain: {legacy:?}");
    let commit = format!("graph:{WORKSPACE_ID}");
    let commit_nodes: Vec<_> = copies
        .iter()
        .filter(|(set, _)| set == &commit)
        .map(|(_, node)| node.as_str())
        .collect();
    assert_eq!(commit_nodes, vec!["0"]);
    for shard in 0..2 {
        let set = format!("search:{WORKSPACE_ID}:1:{shard}");
        let mut nodes: Vec<_> = copies
            .iter()
            .filter(|(id, _)| id == &set)
            .map(|(_, node)| node.as_str())
            .collect();
        nodes.sort_unstable();
        assert_eq!(nodes, vec!["1", "2"], "{set}");
    }
}

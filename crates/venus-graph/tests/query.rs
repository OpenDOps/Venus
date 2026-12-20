//! ss-cluster step-query.
//! `cargo test -p venus-graph --test query` with profile `graph`.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use surrealastic::{shard_set_id, Cluster, Config, Router, Speculative};
use tokio::sync::Semaphore;
use venus_graph::{
    commit_set_id, db_id, ensure_wiki, graph_database, hkey, migrate_allocation, open_writer,
    project, search, set_node_url, Doc, HeadingBlock, LAYOUT_EPOCH,
};

const DOC0: &str = "doca";
const DOC1: &str = "docb";
const MENTION: &str = "11111111-1111-4111-8111-111111111111";
const SHARED: &str = "sharedword";
/// A node that never answers: a loopback listener that accepts every
/// connection and holds it open without a byte, so a read hangs until the
/// router's bound. It sits on loopback because a node off loopback on a
/// plaintext url is refused before the dial (scale-audit L1); the old
/// `192.0.2.1:9` address would now fail at once instead of hanging.
struct Blackhole {
    url: String,
    _thread: thread::JoinHandle<()>,
}

impl Blackhole {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("blackhole bind");
        let url = format!("http://{}", listener.local_addr().expect("blackhole addr"));
        let thread = thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        Self {
            url,
            _thread: thread,
        }
    }
}

struct Env {
    pg: String,
    router: Router,
    layout: surrealastic::Layout,
    ws: String,
    blackhole: Blackhole,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn query_live() {
    let env = env().await;
    merged_words(&env).await;
    without_lease(&env).await;
    heading_keys(&env).await;
    // The four scenarios below use `Router`'s test hooks (fault-only, L9).
    #[cfg(feature = "fault")]
    one_doc(&env).await;
    graph_floor(&env).await;
    exact_lookup(&env).await;
    spread(&env).await;
    failover(&env).await;
    hedge(&env).await;
    short_cursor(&env).await;
    #[cfg(feature = "fault")]
    hedge_error_keeps_primary(&env).await;
    failover_only(&env).await;
    fresh_read(&env).await;
    #[cfg(feature = "fault")]
    fresh_words(&env).await;
    #[cfg(feature = "fault")]
    partial(&env).await;
    pack_lag(&env).await;
    cancel_releases(&env).await;
    statement_stays(&env).await;
    timeout_ejects(&env).await;
    graph_down(&env).await;
    dropped_hit(&env).await;
    postgres_down(&env).await;
    listen_drop(&env).await;
    map_reload(&env).await;
    a_router_read_that_writes_is_refused(env).await;
    the_reader_sign_in_cannot_write(env).await;
    the_router_signs_in_as_the_reader(env).await;
    #[cfg(feature = "fault")]
    a_read_over_a_switched_copy_fails_over(env).await;
}

async fn env() -> &'static Env {
    static ENV: OnceLock<tokio::sync::Mutex<Option<&'static Env>>> = OnceLock::new();
    let slot = ENV.get_or_init(|| tokio::sync::Mutex::new(None));
    let mut guard = slot.lock().await;
    if let Some(env) = *guard {
        return env;
    }
    let built = Box::leak(Box::new(build_env().await));
    *guard = Some(built);
    built
}

async fn build_env() -> Env {
    let world = world();
    let ws = format!("qry{}", std::process::id());
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    ensure_wiki(&world.pg, &ws, 2, 1).await.expect("wiki");
    let cluster = Cluster::connect(&world.pg, config())
        .await
        .expect("cluster");
    let layout = open_writer(&cluster, &ws, "venus-graph")
        .await
        .expect("open")
        .expect("lease");
    project(
        &layout,
        "job-seed",
        &[
            doc(DOC0, "Alphaheading", &format!("{SHARED} alphaonly")),
            doc(DOC1, "Betaheading", &format!("{SHARED} betaonly")),
        ],
    )
    .await
    .expect("seed");
    let router = Router::start(cluster).await.expect("router");
    Env {
        pg: world.pg.clone(),
        router,
        layout,
        ws,
        blackhole: Blackhole::start(),
    }
}

async fn merged_words(env: &Env) {
    let out = wait_search(env, SHARED, None, None).await;
    let ids: Vec<_> = out.hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert!(
        ids.contains(&DOC0) && ids.contains(&DOC1),
        "Merged words {ids:?}"
    );
    assert_eq!(
        out.hits.len(),
        out.hits
            .iter()
            .map(|hit| hit.id.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        "Merged words duplicate"
    );
    assert!(out.partial.is_empty(), "Merged words {:?}", out.partial);
    assert!(out.hits.iter().all(|hit| !hit.unverified), "Merged words");
    let info = sql(
        28730,
        &format!("USE NS graph DB {}; INFO FOR DB;", graph_database(&env.ws)),
    );
    assert!(!info.contains("SEARCH"), "Merged words {info}");
}

/// Without lease: a router in a process that holds no writer lease (no layout)
/// still answers `@@`; only the lag flag is unknown.
async fn without_lease(env: &Env) {
    let out = search(&env.router, None, &env.ws, SHARED, 10, 0, None, None, None)
        .await
        .expect("Without lease");
    let ids: Vec<_> = out.hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert!(
        ids.contains(&DOC0) && ids.contains(&DOC1),
        "Without lease {ids:?}"
    );
    assert_eq!(out.lagging, None, "Without lease");
}

#[cfg(feature = "fault")]
async fn one_doc(env: &Env) {
    let other = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC1));
    let home = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    env.router.testing_reset().await;
    env.router
        .testing_copy_urls(&other, &env.blackhole.url)
        .await;
    let before = env.router.dials(&other).await;
    let named = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        "alphaonly",
        10,
        0,
        Some(DOC0),
        None,
        None,
    )
    .await
    .expect("One doc");
    assert!(
        named
            .hits
            .iter()
            .any(|hit| hit.doc_id == DOC0 && hit.text.contains("Alphaheading")),
        "One doc {named:?}"
    );
    assert!(
        named
            .partial
            .iter()
            .all(|part| part.shard != shard_of(DOC1)),
        "One doc {:?}",
        named.partial
    );
    assert_eq!(
        env.router.dials(&other).await,
        before,
        "One doc dialed {other}"
    );
    assert!(env.router.dials(&home).await > 0, "One doc");
    let started = Instant::now();
    let open = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("One doc");
    assert!(
        started.elapsed() < Duration::from_millis(3500),
        "One doc {:?}",
        started.elapsed()
    );
    assert!(
        open.partial
            .iter()
            .any(|part| part.shard == shard_of(DOC1) && part.reason == "timeout"),
        "One doc {:?}",
        open.partial
    );
    env.router.reload().await;
}

async fn exact_lookup(env: &Env) {
    let _stopped = stop(&["surreal-search-0", "surreal-search-1"]);
    let hits = venus_graph::exact(&env.router, &env.ws, MENTION, None)
        .await
        .expect("Exact");
    assert!(
        hits.iter()
            .any(|hit| hit.norm == MENTION && (hit.doc_id == DOC0 || hit.doc_id == DOC1)),
        "Exact {hits:?}"
    );
    drop(_stopped);
    for port in [28731_u16, 28732] {
        wait_port(port);
    }
    settle(env).await;
}

async fn graph_floor(env: &Env) {
    env.router.testing_reset().await;
    let text = env
        .router
        .read_set(
            &commit_set_id(&env.ws),
            "SELECT VALUE applied_lsn FROM ONLY _repl:state",
            None,
            None,
            Duration::from_secs(2),
        )
        .await
        .map(|value| value.to_string())
        .expect("Graph floor");
    let lsn = leading_number(&text);
    let hits = venus_graph::exact(&env.router, &env.ws, MENTION, Some(lsn))
        .await
        .expect("Graph floor");
    assert!(
        hits.iter().any(|hit| hit.norm == MENTION),
        "Graph floor {hits:?}"
    );
    let err = venus_graph::exact(&env.router, &env.ws, MENTION, Some(lsn + 1))
        .await
        .expect_err("Graph floor");
    assert!(
        err.chain()
            .any(|cause| cause.to_string().to_ascii_lowercase().contains("behind")),
        "Graph floor {err:#}"
    );
    let fresh = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        Some(lsn),
    )
    .await
    .expect("Graph floor");
    assert!(
        fresh
            .hits
            .iter()
            .any(|hit| !hit.unverified && (hit.doc_id == DOC0 || hit.doc_id == DOC1)),
        "Graph floor {fresh:?}"
    );
    let ahead = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        Some(lsn + 1),
    )
    .await
    .expect("Graph floor");
    assert!(
        !ahead.hits.is_empty() && ahead.hits.iter().all(|hit| hit.unverified),
        "Graph floor {ahead:?}"
    );
}

fn leading_number(text: &str) -> i64 {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("Graph floor {text}"))
}

async fn spread(env: &Env) {
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, 0);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let nodes = env.router.candidate_nodes(&set).await;
        if nodes.len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "Spread {nodes:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    env.router.testing_reset().await;
    // Warm-up: the choice follows each copy's observed latency, and the first
    // samples are noise (a single slow read early on moved the split to
    // 601/399). The 1 000 counted reads start after it (monitor review T5).
    for _ in 0..200 {
        let _ = env
            .router
            .read_set(&set, "SELECT applied_lsn FROM _repl:state", None, None, Duration::from_secs(2))
            .await;
    }
    // Then the burst's own shape, uncounted: at 48 in flight each node dials
    // its other maintenance sockets and its queue settles, and until they
    // have, the first few hundred reads go to whichever node finished its
    // first reads sooner (383/617, 2026-12-14), and nearly every hedge of the
    // burst fires in that time. The counted reads start in the steady split.
    let _ = burst(env, &set, 500).await;
    let warm = env.router.node_hits().await;
    let bad = burst(env, &set, 1000).await;
    assert!(
        bad.is_empty(),
        "Spread {bad:?} nodes={:?} map={:?}",
        env.router.candidate_nodes(&set).await,
        map_rows(&env.pg).await
    );
    let hits = env.router.node_hits().await;
    let a = hits.get("1").copied().unwrap_or(0) - warm.get("1").copied().unwrap_or(0);
    let b = hits.get("2").copied().unwrap_or(0) - warm.get("2").copied().unwrap_or(0);
    let total = a + b;
    assert_eq!(total, 1000, "Spread {hits:?}");
    let share = a as f64 / total as f64;
    assert!((0.40..=0.60).contains(&share), "Spread {a} {b}");
}

/// `n` reads of `_repl:state` on `set`, 48 in flight: the failed ones, by reason.
async fn burst(env: &Env, set: &str, n: usize) -> std::collections::HashMap<String, u32> {
    let sem = std::sync::Arc::new(Semaphore::new(48));
    let mut tasks = Vec::new();
    for _ in 0..n {
        let router = env.router.clone();
        let sem = sem.clone();
        let set = set.to_string();
        tasks.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.expect("permit");
            router
                .read_set(
                    &set,
                    "SELECT applied_lsn FROM _repl:state",
                    None,
                    None,
                    Duration::from_secs(2),
                )
                .await
        }));
    }
    let mut bad: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for task in tasks {
        if let Err(err) = task.await.expect("Spread") {
            *bad.entry(err).or_insert(0) += 1;
        }
    }
    bad
}

async fn failover(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let before = map_membership(&env.pg).await;
    let _stopped = stop(&["surreal-search-0"]);
    let out = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Failover");
    let ids: Vec<_> = out.hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert!(
        ids.contains(&DOC0) && ids.contains(&DOC1),
        "Failover {ids:?} {:?}",
        out.partial
    );
    let hits = env.router.node_hits().await;
    assert!(hits.get("2").copied().unwrap_or(0) > 0, "Failover {hits:?}");
    assert_eq!(hits.get("1").copied().unwrap_or(0), 0, "Failover {hits:?}");
    assert_eq!(map_membership(&env.pg).await, before, "Failover");
    drop(_stopped);
    wait_port(28731);
    settle(env).await;
}

async fn hedge(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    let choice = env.router.first_choice(&set).await.expect("Hedge");
    let service = if choice == "1" {
        "surreal-search-0"
    } else {
        "surreal-search-1"
    };
    let before = env.router.hedges();
    let started = Instant::now();
    let _paused = pause(&[service]);
    let text = env
        .router
        .read_set(
            &set,
            "SELECT text FROM heading",
            None,
            None,
            Duration::from_secs(2),
        )
        .await
        .map(|value| value.to_string())
        .expect("Hedge");
    assert!(
        text.contains("Alphaheading") || text.contains("alpha"),
        "Hedge {text}"
    );
    assert_eq!(env.router.hedges(), before + 1, "Hedge");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "Hedge {:?}",
        started.elapsed()
    );
    drop(_paused);
    wait_port(if choice == "1" { 28731 } else { 28732 });
}

async fn short_cursor(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    let before = env.router.candidate_nodes(&set).await;
    let started = Instant::now();
    let err = env
        .router
        .read_set(
            &set,
            "SELECT text FROM heading LIMIT 1",
            Some(1_000_000_000),
            None,
            Duration::from_secs(2),
        )
        .await
        .expect_err("Short cursor");
    assert_eq!(err, "behind", "Short cursor {err}");
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "Short cursor {:?}",
        started.elapsed()
    );
    assert_eq!(
        env.router.candidate_nodes(&set).await,
        before,
        "Short cursor ejected"
    );
}

/// A hedge that fails ejects only that copy and leaves the first copy running.
/// The first copy is held 300 ms by a paused container and released: `SLEEP`
/// is not a statement the router sends (scale-audit M18).
#[cfg(feature = "fault")]
async fn hedge_error_keeps_primary(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    let choice = env.router.first_choice(&set).await.expect("Hedge error");
    let hedge_node = if choice == "1" { "2" } else { "1" };
    env.router
        .testing_node_url(hedge_node, "http://127.0.0.1:1")
        .await;
    let before = env.router.hedges();
    let started = Instant::now();
    let service = if choice == "1" {
        "surreal-search-0"
    } else {
        "surreal-search-1"
    };
    let paused = pause(&[service]);
    let router = env.router.clone();
    let set_id = set.clone();
    let read = tokio::spawn(async move {
        router
            .read_set(
                &set_id,
                "SELECT text FROM heading",
                None,
                None,
                Duration::from_secs(2),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(paused);
    let text = read
        .await
        .expect("Hedge error: the read task")
        .expect("Hedge error")
        .to_string();
    assert!(
        text.contains("Alphaheading") || text.contains("alpha"),
        "Hedge error {text}"
    );
    assert!(env.router.hedges() >= before + 1, "Hedge error");
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "Hedge error {:?}",
        started.elapsed()
    );
    let left = env.router.candidate_nodes(&set).await;
    assert!(
        left.iter().any(|node| node == &choice),
        "Hedge error primary {left:?}"
    );
    assert!(
        !left.iter().any(|node| node == hedge_node),
        "Hedge error ejected {left:?}"
    );
    env.router.reload().await;
    env.router.testing_reset().await;
}

async fn failover_only(env: &Env) {
    let mut config = config();
    config.speculative = Speculative::Failover;
    let cluster = Cluster::connect(&env.pg, config)
        .await
        .expect("Failover only");
    let router = Router::start(cluster).await.expect("Failover only");
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    let choice = router.first_choice(&set).await.expect("Failover only");
    let service = if choice == "1" {
        "surreal-search-0"
    } else {
        "surreal-search-1"
    };
    let started = Instant::now();
    let _paused = pause(&[service]);
    let err = router
        .read_set(
            &set,
            "SELECT text FROM heading",
            None,
            None,
            Duration::from_millis(500),
        )
        .await;
    assert!(err.is_err(), "Failover only {err:?}");
    assert_eq!(router.hedges(), 0, "Failover only");
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "Failover only {:?}",
        started.elapsed()
    );
    drop(_paused);
    wait_port(if choice == "1" { 28731 } else { 28732 });
}

async fn fresh_read(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    {
        let _paused = pause(&["surreal-search-1"]);
        project(
            &env.layout,
            "job-fresh",
            &[doc(DOC0, "Newheading", &format!("{SHARED} alphaonly"))],
        )
        .await
        .expect("Fresh read");
    }
    let lsn = applied(&env.pg, &set, "1").await;
    env.router.testing_inflight("1", 50).await;
    let text = env
        .router
        .read_set(
            &set,
            "SELECT text FROM heading WHERE doc_id = 'doca'",
            None,
            Some(lsn),
            Duration::from_secs(2),
        )
        .await
        .map(|value| value.to_string())
        .expect("Fresh read");
    assert!(text.contains("Newheading"), "Fresh read {text}");
    assert!(!text.contains("Alphaheading"), "Fresh read {text}");
    env.router.testing_inflight("1", 0).await;
    let _ = env.layout.catch_up(&set).await;
}

#[cfg(feature = "fault")]
async fn fresh_words(env: &Env) {
    settle(env).await;
    {
        let _paused = pause(&["surreal-search-1"]);
        let commit = project(
            &env.layout,
            "job-words",
            &[doc(DOC0, "Freshheading", &format!("{SHARED} alphaonly"))],
        )
        .await
        .expect("Fresh words");
        drop(_paused);
        let out = search(
            &env.router,
            Some(&env.layout),
            &env.ws,
            "alphaonly",
            10,
            0,
            Some(DOC0),
            Some(commit),
            None,
        )
        .await
        .expect("Fresh words");
        assert!(
            out.hits.iter().any(|hit| hit.text.contains("Freshheading")),
            "Fresh words {out:?}"
        );
        assert!(
            out.hits.iter().all(|hit| !hit.text.contains("Newheading")),
            "Fresh words {out:?}"
        );
    }
    let commit = {
        // The write below can mark the paused copies `lagging` before the read
        // (its shard apply times out). Then no copy is in sync and the shard
        // reads `behind`, which the rule also allows. This half checks the
        // other branch, a copy that does not answer: the router keeps the map
        // it had, with both copies in sync (monitor review T4).
        env.router.freeze_map(true);
        let _paused = pause(&["surreal-search-0", "surreal-search-1"]);
        let commit = project(
            &env.layout,
            "job-queued",
            &[doc(DOC0, "Queuedheading", &format!("{SHARED} alphaonly"))],
        )
        .await
        .expect("Fresh words");
        let started = Instant::now();
        let out = search(
            &env.router,
            Some(&env.layout),
            &env.ws,
            "alphaonly",
            10,
            0,
            Some(DOC0),
            Some(commit),
            None,
        )
        .await
        .expect("Fresh words");
        assert!(
            out.partial
                .iter()
                .any(|part| part.shard == shard_of(DOC0) && part.reason == "timeout"),
            "Fresh words {:?}",
            out.partial
        );
        assert!(
            started.elapsed() < Duration::from_millis(2500)
                && started.elapsed() >= Duration::from_millis(1500),
            "Fresh words {:?}",
            started.elapsed()
        );
        assert!(
            out.hits
                .iter()
                .all(|hit| !hit.text.contains("Freshheading")),
            "Fresh words {out:?}"
        );
        env.router.freeze_map(false);
        commit
    };
    let _ = commit;
    settle(env).await;
    env.router.testing_reset().await;
}

#[cfg(feature = "fault")]
async fn partial(env: &Env) {
    settle(env).await;
    let shard = shard_of(DOC1);
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard);
    env.router.testing_copy_urls(&set, &env.blackhole.url).await;
    let started = Instant::now();
    let out = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Partial");
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "Partial {:?}",
        started.elapsed()
    );
    assert!(
        out.hits.iter().any(|hit| hit.doc_id == DOC0),
        "Partial {out:?}"
    );
    assert!(
        out.partial
            .iter()
            .any(|part| part.shard == shard && part.reason == "timeout"),
        "Partial {:?}",
        out.partial
    );
    env.router.reload().await;
    env.router.testing_reset().await;
    for shard in 0..2 {
        let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard);
        env.router.testing_copy_urls(&set, &env.blackhole.url).await;
    }
    let started = Instant::now();
    let out = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Partial");
    assert!(
        started.elapsed() < Duration::from_millis(2500)
            && started.elapsed() >= Duration::from_millis(1500),
        "Partial both {:?}",
        started.elapsed()
    );
    for shard in 0..2 {
        assert!(
            out.partial
                .iter()
                .any(|part| part.shard == shard && part.reason == "timeout"),
            "Partial both {:?}",
            out.partial
        );
    }
    env.router.reload().await;
    env.router.testing_reset().await;
}

async fn pack_lag(env: &Env) {
    settle(env).await;
    let commit = {
        let _paused = pause(&["surreal-search-0", "surreal-search-1"]);
        let caught_up = search(
            &env.router,
            Some(&env.layout),
            &env.ws,
            "alphaonly",
            10,
            0,
            Some(DOC0),
            None,
            None,
        )
        .await
        .expect("Pack lag");
        assert_eq!(caught_up.lagging, Some(false), "Pack lag probe {:?}", caught_up.partial);
        let commit = project(
            &env.layout,
            "job-lag",
            &[doc(DOC0, "Lagheading", &format!("{SHARED} alphaonly"))],
        )
        .await
        .expect("Pack lag");
        let out = search(
            &env.router,
            Some(&env.layout),
            &env.ws,
            "alphaonly",
            10,
            0,
            Some(DOC0),
            Some(commit),
            None,
        )
        .await
        .expect("Pack lag");
        assert_eq!(out.lagging, Some(true), "Pack lag");
        commit
    };
    let _ = commit;
    settle(env).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let out = search(
            &env.router,
            Some(&env.layout),
            &env.ws,
            "alphaonly",
            10,
            0,
            Some(DOC0),
            None,
            None,
        )
        .await
        .expect("Pack lag");
        if out.lagging == Some(false) {
            break;
        }
        assert!(Instant::now() < deadline, "Pack lag");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A read the caller drops releases its in-flight count, and the next read
/// is not stuck behind it. The dropped read cannot answer: the set's copies
/// point at the blackhole address until `reload` (`SLEEP` is not a statement
/// the router sends, scale-audit M18).
async fn cancel_releases(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = commit_set_id(&env.ws);
    let choice = env.router.first_choice(&set).await.expect("Cancel");
    env.router.testing_copy_urls(&set, &env.blackhole.url).await;
    let router = env.router.clone();
    let set_id = set.clone();
    let slow = tokio::spawn(async move {
        router
            .read_set(
                &set_id,
                "SELECT text FROM heading LIMIT 1",
                None,
                None,
                Duration::from_secs(2),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        env.router.testing_load(&choice) >= 1,
        "Cancel load {}",
        env.router.testing_load(&choice)
    );
    slow.abort();
    let _ = slow.await;
    assert_eq!(env.router.testing_load(&choice), 0, "Cancel inflight");
    env.router.reload().await;
    let started = Instant::now();
    let text = env
        .router
        .read_set(
            &set,
            "SELECT text FROM heading LIMIT 1",
            None,
            None,
            Duration::from_secs(2),
        )
        .await
        .map(|value| value.to_string())
        .expect("Cancel");
    assert!(
        text.contains("heading") || text.contains("[]"),
        "Cancel {text}"
    );
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "Cancel {:?}",
        started.elapsed()
    );
}

async fn statement_stays(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    wait_served(env, &set, "Statement").await;
    let before = env.router.candidate_nodes(&set).await;
    let err = env
        .router
        .read_set(&set, "SELECT 1 AS n", None, None, Duration::from_secs(2))
        .await
        .expect_err("Statement");
    assert_ne!(err, "timeout", "Statement {err}");
    assert_ne!(err, "behind", "Statement {err}");
    assert!(
        err.to_ascii_lowercase().contains("parse error"),
        "Statement {err}"
    );
    assert_eq!(
        env.router.candidate_nodes(&set).await,
        before,
        "Statement ejected"
    );
    let text = env
        .router
        .read_set(
            &set,
            "SELECT text FROM heading LIMIT 1",
            None,
            None,
            Duration::from_secs(2),
        )
        .await
        .map(|value| value.to_string())
        .expect("Statement");
    assert!(
        text.contains("heading") || text.contains("Alpha"),
        "Statement {text}"
    );
}

async fn timeout_ejects(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    assert!(
        env.router.candidate_nodes(&set).await.len() >= 2,
        "Timeout eject"
    );
    let _paused = pause(&["surreal-search-0", "surreal-search-1"]);
    let err = env
        .router
        .read_set(
            &set,
            "SELECT text FROM heading LIMIT 1",
            None,
            None,
            Duration::from_millis(400),
        )
        .await
        .expect_err("Timeout eject");
    assert_eq!(err, "timeout", "Timeout eject {err}");
    assert!(
        env.router.candidate_nodes(&set).await.is_empty(),
        "Timeout eject {:?}",
        env.router.candidate_nodes(&set).await
    );
    drop(_paused);
    wait_port(28731);
    wait_port(28732);
    env.router.testing_reset().await;
}

async fn graph_down(env: &Env) {
    settle(env).await;
    let _stopped = stop(&["surreal-graph"]);
    let out = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Graph down");
    assert!(out.hits.len() >= 2, "Graph down {out:?}");
    assert!(
        out.hits.iter().all(|hit| hit.unverified),
        "Graph down {out:?}"
    );
    assert!(
        out.hits
            .iter()
            .any(|hit| hit.doc_id == DOC0 && !hit.text.is_empty() && !hit.block_id.is_empty()),
        "Graph down {out:?}"
    );
    assert!(
        out.hits
            .iter()
            .any(|hit| !hit.title.is_empty() && !hit.git_path.is_empty()),
        "Graph down {out:?}"
    );
    drop(_stopped);
    wait_port(28730);
}

/// The hydrate read of one heading, as `search` sends it.
fn hydrate_probe(heading: &str) -> String {
    format!(
        "SELECT type::string(id) AS rid, doc_id, block_id, level, text, \
         type::thing('page', doc_id).title AS title, \
         type::thing('page', doc_id).git_path AS git_path \
         FROM {heading}"
    )
}

async fn heading_keys(env: &Env) {
    project(
        &env.layout,
        "job-headings",
        &[
            doc_blocks(
                "pair",
                "Title pair",
                &[
                    ("h1", "Oneheading", "pairword one"),
                    ("h2", "Twoheading", "pairword two"),
                ],
            ),
            doc_blocks("bare", "", &[("h1", "Bareheading", "bareword body")]),
        ],
    )
    .await
    .expect("Heading keys");
    let both = wait_search(env, "pairword", None, None).await;
    assert_eq!(both.hits.len(), 2, "Two headings {both:?}");
    assert!(
        both.hits.iter().all(|hit| hit.doc_id == "pair"
            && hit.level == 1
            && !hit.unverified
            && hit.title == "Title pair"),
        "Two headings {both:?}"
    );
    assert!(
        both.hits
            .iter()
            .any(|hit| hit.block_id == "h1" && hit.text == "Oneheading"),
        "Two headings {both:?}"
    );
    assert!(
        both.hits
            .iter()
            .any(|hit| hit.block_id == "h2" && hit.text == "Twoheading"),
        "Two headings {both:?}"
    );

    let empty = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        "bareword",
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Empty title");
    assert_eq!(empty.hits.len(), 1, "Empty title {empty:?}");
    assert!(empty.hits[0].title.is_empty(), "Empty title {empty:?}");
    assert_eq!(empty.hits[0].text, "Bareheading", "Empty title {empty:?}");
    assert_eq!(empty.hits[0].block_id, "h1", "Empty title {empty:?}");
    assert!(!empty.hits[0].unverified, "Empty title {empty:?}");

    let gone = sql(
        28730,
        &format!(
            "USE NS graph DB {}; DELETE heading:['pair', 'h2'];",
            graph_database(&env.ws)
        ),
    );
    assert!(
        !gone.to_ascii_lowercase().contains("error"),
        "Missing heading {gone}"
    );
    let left = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        "pairword",
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Missing heading");
    assert_eq!(left.hits.len(), 1, "Missing heading {left:?}");
    assert_eq!(left.hits[0].block_id, "h1", "Missing heading {left:?}");
    assert_eq!(left.hits[0].text, "Oneheading", "Missing heading {left:?}");

    let fixture = wait_search(env, SHARED, None, None).await;
    assert!(
        fixture
            .hits
            .iter()
            .any(|hit| hit.doc_id == DOC0 && hit.block_id == "h1" && hit.text == "Alphaheading"),
        "One heading {fixture:?}"
    );
    assert!(
        fixture
            .hits
            .iter()
            .any(|hit| hit.doc_id == DOC1 && hit.block_id == "h1" && hit.text == "Betaheading"),
        "One heading {fixture:?}"
    );
}

async fn dropped_hit(env: &Env) {
    settle(env).await;
    // `graph_down` restarted the graph, and its failed hydrate dropped the
    // router's sockets to it: a fresh dial with its sign-in costs about the
    // whole hydrate budget (97 ms and 108 ms measured), and the search's
    // hydrate read has that budget alone. Wait until a hydrate-sized read on
    // the commit set answers within it. The 2 s read before each attempt
    // opens a socket; a read that times out ejects the copy for 5 s and
    // drops its sockets, so each retry starts from a reset router.
    let set = commit_set_id(&env.ws);
    let probe = hydrate_probe(&format!("heading:['{DOC1}', 'h1']"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        env.router.testing_reset().await;
        let _ = env
            .router
            .read_set(&set, &probe, None, None, Duration::from_secs(2))
            .await;
        let out = env
            .router
            .read_set(&set, &probe, None, None, env.router.hydrate_budget())
            .await;
        if out.is_ok() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Dropped hit warm {out:?} nodes={:?} map={:?}",
            env.router.candidate_nodes(&set).await,
            map_rows(&env.pg).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let gone = sql(
        28730,
        &format!(
            "USE NS graph DB {}; DELETE page:{DOC0}; DELETE heading:['{DOC0}', 'h1'];",
            graph_database(&env.ws)
        ),
    );
    assert!(
        !gone.to_ascii_lowercase().contains("error"),
        "Dropped hit {gone}"
    );
    let out = search(
        &env.router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Dropped hit");
    assert!(
        out.hits.iter().all(|hit| hit.doc_id != DOC0),
        "Dropped hit {out:?}"
    );
    assert!(
        out.hits.iter().any(|hit| hit.doc_id == DOC1),
        "Dropped hit {out:?}"
    );
}

async fn postgres_down(env: &Env) {
    let cluster = Cluster::connect(&env.pg, config())
        .await
        .expect("Postgres down");
    let router = Router::start(cluster).await.expect("Postgres down");
    router.close_store().await;
    let out = search(
        &router,
        Some(&env.layout),
        &env.ws,
        SHARED,
        10,
        0,
        None,
        None,
        None,
    )
    .await
    .expect("Postgres down");
    let ids: Vec<_> = out.hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert!(
        ids.contains(&DOC0) || ids.contains(&DOC1),
        "Postgres down {out:?}"
    );
}

async fn listen_drop(env: &Env) {
    let cluster = Cluster::connect(&env.pg, config())
        .await
        .expect("Listen drop");
    let router = Router::start(cluster).await.expect("Listen drop");
    let set = commit_set_id(&env.ws);
    assert!(router.first_choice(&set).await.is_some(), "Listen drop");
    let kept = router.clone();
    drop(router);
    assert!(kept.first_choice(&set).await.is_some(), "Listen drop");
    drop(kept);
}

async fn map_reload(env: &Env) {
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, 0);
    let pool = sqlx::PgPool::connect(&env.pg).await.expect("Map reload");
    sqlx::query("UPDATE repl_copy SET state = 'lagging' WHERE set_id = $1 AND node_id = '2'")
        .bind(&set)
        .execute(&pool)
        .await
        .expect("Map reload");
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let nodes = env.router.candidate_nodes(&set).await;
        if !nodes.iter().any(|node| node == "2") {
            break;
        }
        assert!(Instant::now() < deadline, "Map reload {nodes:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    env.router.block_notify();
    sqlx::query("UPDATE repl_copy SET state = 'in_sync' WHERE set_id = $1 AND node_id = '2'")
        .bind(&set)
        .execute(&pool)
        .await
        .expect("Map reload");
    let deadline = Instant::now() + Duration::from_secs(33);
    loop {
        let nodes = env.router.candidate_nodes(&set).await;
        if nodes.iter().any(|node| node == "2") {
            break;
        }
        assert!(Instant::now() < deadline, "Map reload {nodes:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The read-only sign-in of the router and the monitor (scale-audit M18): the
/// `Config` defaults, which every search node and graph node is given by
/// `Cluster::ensure` before its first copy is read.
const READER: (&str, &str) = ("venus_reader", "venus_reader");

/// scale-audit M18: the router sends reads only. A write, alone or wrapped in
/// a `SELECT`'s subquery, is refused before it is sent, and the row is as it
/// was. Before the fix the router sent the `UPDATE` as root and it landed.
async fn a_router_read_that_writes_is_refused(env: &Env) {
    settle(env).await;
    env.router.testing_reset().await;
    let set = commit_set_id(&env.ws);
    let probe = format!("SELECT VALUE text FROM heading:['{DOC1}', 'h1']");
    let before = env
        .router
        .read_set(&set, &probe, None, None, Duration::from_secs(2))
        .await
        .map(|value| value.to_string())
        .expect("Refused write: probe");
    assert!(before.contains("Betaheading"), "Refused write {before}");
    for (sql, refused) in [
        (
            "UPDATE heading SET text = 'written by the router'",
            "update",
        ),
        (
            "SELECT * FROM (UPDATE heading SET text = 'written by the router' RETURN AFTER)",
            "update",
        ),
        ("SELECT * FROM (DELETE heading)", "delete"),
        ("SELECT * FROM (REMOVE TABLE heading)", "remove"),
    ] {
        let err = env
            .router
            .read_set(&set, sql, None, None, Duration::from_secs(2))
            .await
            .expect_err("Refused write: the router sent a write");
        assert!(
            err.to_ascii_lowercase().contains(refused),
            "Refused write {sql}: {err}"
        );
        let nodes = env.router.candidate_nodes(&set).await;
        assert!(!nodes.is_empty(), "Refused write ejected {nodes:?}");
    }
    let after = env
        .router
        .read_set(&set, &probe, None, None, Duration::from_secs(2))
        .await
        .map(|value| value.to_string())
        .expect("Refused write: probe");
    assert_eq!(before, after, "Refused write: a router read wrote");
}

/// scale-audit M18: the router's and the monitor's sign-in is the namespace's
/// `Viewer` user, and the engine holds the role. Over that sign-in a write
/// changes nothing and DDL is refused. Before the fix no such user existed:
/// the sign-in itself failed, every connection being root.
async fn the_reader_sign_in_cannot_write(env: &Env) {
    let database = graph_database(&env.ws);
    let heading = format!("SELECT text FROM heading:['{DOC1}', 'h1']");
    let before = sql(28730, &format!("USE NS graph DB {database}; {heading};"));
    assert!(before.contains("Betaheading"), "Reader {before}");
    let db = surrealdb::Surreal::new::<surrealdb::engine::remote::ws::Ws>((
        "127.0.0.1:28730",
        surrealdb::opt::Config::new(),
    ))
    .await
    .expect("Reader: dial the graph node");
    db.signin(surrealdb::opt::auth::Namespace {
        namespace: "graph",
        username: READER.0,
        password: READER.1,
    })
    .await
    .expect("Reader: the reader user is defined on namespace graph (scale-audit M18)");
    db.use_ns("graph").await.expect("Reader: ns");
    db.use_db(&database).await.expect("Reader: db");
    let mut read = db
        .query(heading.as_str())
        .await
        .expect("Reader: the read was sent");
    let rows: Vec<serde_json::Value> = read.take(0).unwrap();
    assert_eq!(rows.len(), 1, "Reader: the reader reads {rows:?}");
    assert!(rows[0]["text"].is_string(), "Reader: {rows:?}");

    let written = db
        .query("UPDATE heading SET text = 'written by the reader'")
        .await
        .expect("Reader: the write was sent");
    match written.check() {
        Ok(mut response) => {
            let rows: Vec<serde_json::Value> = response.take(0).unwrap();
            assert!(rows.is_empty(), "Reader: the reader updated {rows:?}");
        }
        Err(err) => assert!(
            err.to_string().contains("Not enough permissions"),
            "Reader: {err}"
        ),
    }
    let ddl = db
        .query("DEFINE TABLE reader_probe SCHEMALESS")
        .await
        .expect("Reader: the DDL was sent")
        .check()
        .expect_err("Reader: the reader defined a table");
    assert!(
        ddl.to_string().contains("Not enough permissions"),
        "Reader: {ddl}"
    );
    let after = sql(28730, &format!("USE NS graph DB {database}; {heading};"));
    assert_eq!(
        untimed(&before),
        untimed(&after),
        "Reader: the reader wrote to the graph set"
    );
    let probe = sql(28730, &format!("USE NS graph DB {database}; INFO FOR DB;"));
    assert!(
        !probe.contains("reader_probe"),
        "Reader: the reader defined a table {probe}"
    );
}

/// An `/sql` reply without the engine's per-statement `time`, so two read-backs
/// of the same rows compare equal.
fn untimed(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("\"time\":\"") {
        out.push_str(&rest[..at]);
        let after = &rest[at..];
        let end = after[8..]
            .find('"')
            .map(|n| 8 + n + 1)
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// scale-audit M18: the router's own sockets are the reader's. With a
/// password the nodes do not know, a read fails with the sign-in refusal
/// itself, and the node stays eligible: root would have answered, and a link
/// error would have ejected the node and retried elsewhere.
async fn the_router_signs_in_as_the_reader(env: &Env) {
    let set = shard_set_id(&db_id(&env.ws), LAYOUT_EPOCH, shard_of(DOC0));
    let mut config = config();
    config.surreal_reader_pass = "not-the-reader-password".to_string();
    let cluster = Cluster::connect(&env.pg, config)
        .await
        .expect("Reader router");
    let router = Router::start(cluster).await.expect("Reader router");
    let before = router.candidate_nodes(&set).await;
    assert!(!before.is_empty(), "Reader router {before:?}");
    let err = router
        .read_set(
            &set,
            "SELECT text FROM heading LIMIT 1",
            None,
            None,
            Duration::from_secs(2),
        )
        .await
        .expect_err("Reader router: a wrong reader password must fail the read");
    assert!(err.contains("signin refused"), "Reader router {err}");
    assert_eq!(
        router.candidate_nodes(&set).await,
        before,
        "Reader router: a sign-in refusal ejected a node"
    );
    // A hedge may leave before the refusal arrives: it is a second read, not
    // an ejection, and at most one goes per read.
    assert!(router.hedges() <= 1, "Reader router");
}

/// scale-audit M14: a copy switches to the database a rebuild filled, and a
/// router's cached map names the previous one until its next reload (200 ms
/// after a notice; a whole `map_reload` when the listener reconnects). The map
/// is frozen here, so it never reloads. These nodes do not run `--strict`:
/// `USE` does not check the database, and the read of the dropped one runs on
/// an empty database the engine defines for that statement alone (probe
/// M14-probe-1.log). So before the fix the read that met the switched copy
/// answered `[]`: a shard without its hits, and nothing to fail over on. (In
/// strict mode the engine answers `The database '…' does not exist`, which the
/// router now counts as a link failure.) The previous database now stays one
/// `map_reload` interval after the switch, and the read right after it is
/// answered from it. Once it is dropped, a read with the `behind` guard fails
/// over to the other copy, and one without the guard answers `[]` again: the
/// window a router still sees whose map is stale for longer than the interval.
/// Its own workspace and cluster: the interval is 3 s here, and no hedge, so
/// each read goes to one copy.
#[cfg(feature = "fault")]
async fn a_read_over_a_switched_copy_fails_over(env: &Env) {
    let ws = format!("qrm{}", std::process::id());
    ensure_wiki(&env.pg, &ws, 2, 1).await.expect("M14 wiki");
    let mut config = config();
    config.map_reload = Duration::from_secs(3);
    config.speculative = Speculative::Failover;
    let cluster = Cluster::connect(&env.pg, config)
        .await
        .expect("M14 cluster");
    let layout = open_writer(&cluster, &ws, "venus-graph")
        .await
        .expect("M14 open")
        .expect("M14 lease");
    project(
        &layout,
        "job-m14",
        &[doc(DOC0, "Switchedheading", &format!("{SHARED} m14only"))],
    )
    .await
    .expect("M14 project");
    let router = Router::start(cluster.clone()).await.expect("M14 router");
    settle_layout(&layout, &ws).await;
    let set = shard_set_id(&db_id(&ws), LAYOUT_EPOCH, shard_of(DOC0));
    let read = "SELECT text FROM heading";
    let Copy {
        namespace,
        database: previous,
        port,
    } = copy_of(&env.pg, &set, "2").await;
    // The copy's position as the copy itself states it: `repl_copy.applied_lsn`
    // is stored by the position sweep, on its own cadence.
    let lsn = leading_number(
        &router
            .read_set(
                &set,
                "SELECT VALUE applied_lsn FROM ONLY _repl:state",
                None,
                None,
                Duration::from_secs(2),
            )
            .await
            .expect("M14: the copy's state")
            .to_string(),
    );
    assert!(lsn >= 1, "M14: the shard holds no entry: {lsn}");
    router.reload().await;
    router.freeze_map(true);
    // The awaited switch: `refill_copy_now` returns after the copy serves its
    // built database.
    layout.refill_copy_now(&set, "2").await.expect("M14 refill");
    let now = copy_of(&env.pg, &set, "2").await.database;
    assert_ne!(now, previous, "M14: the copy did not switch");
    // Every read picks the rebuilt copy: the other one is pinned busy.
    router.testing_reset().await;
    router.testing_inflight("1", 50).await;
    // Right after the switch the frozen map names the previous database.
    let text = router
        .read_set(&set, read, None, None, Duration::from_secs(2))
        .await
        .expect("M14: a read that meets the switched copy")
        .to_string();
    assert!(
        text.contains("Switchedheading"),
        "M14: the read met the switched copy through the frozen map and answered: {text}"
    );
    let hits = router.node_hits().await;
    assert_eq!(hits.get("2").copied(), Some(1), "M14 hits {hits:?}");
    assert!(!hits.contains_key("1"), "M14 hits {hits:?}");
    // The previous database is still on the node. Its name is a prefix of the
    // built one, so it is looked up as a whole key.
    let info = || sql(port, &format!("USE NS {namespace}; INFO FOR NS;"));
    let listed = info();
    assert!(
        listed.contains(&format!("\"{previous}\":")),
        "M14: the previous database was dropped at the switch: {listed}"
    );
    // One interval later it is gone.
    let deadline = Instant::now() + Duration::from_secs(10);
    while info().contains(&format!("\"{previous}\":")) {
        assert!(
            Instant::now() < deadline,
            "M14: the previous database stayed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The frozen map still names it. With the guard the empty database
    // answers `behind`, and the read fails over to the other copy.
    let text = router
        .read_set(&set, read, None, Some(lsn), Duration::from_secs(2))
        .await
        .expect("M14: the guarded read fails over")
        .to_string();
    assert!(
        text.contains("Switchedheading"),
        "M14: the guarded read answered: {text}"
    );
    let hits = router.node_hits().await;
    assert_eq!(hits.get("1").copied(), Some(1), "M14 hits {hits:?}");
    assert_eq!(hits.get("2").copied(), Some(1), "M14 hits {hits:?}");
    assert_eq!(router.failovers(), 1, "M14");
    // Without the guard the stale name answers empty, from the switched copy.
    let text = router
        .read_set(&set, read, None, None, Duration::from_secs(2))
        .await
        .expect("M14: the unguarded read")
        .to_string();
    assert_eq!(text, "[]", "M14: the unguarded read answered: {text}");
    let hits = router.node_hits().await;
    assert_eq!(hits.get("2").copied(), Some(2), "M14 hits {hits:?}");
    router.freeze_map(false);
    router.reload().await;
    router.testing_reset().await;
    drop(router);
    drop(layout);
}

/// `node`'s copy of `set` as Postgres holds it: the set's namespace, the
/// database the copy serves, and the node's port.
struct Copy {
    namespace: String,
    database: String,
    port: u16,
}

async fn copy_of(pg: &str, set: &str, node: &str) -> Copy {
    let pool = sqlx::PgPool::connect(pg).await.expect("copy_of");
    let (namespace, database, url) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT s.namespace, COALESCE(c.database, s.database), n.url
         FROM repl_set s
         JOIN repl_copy c ON c.set_id = s.set_id
         JOIN repl_node n ON n.node_id = c.node_id
         WHERE s.set_id = $1 AND c.node_id = $2",
    )
    .bind(set)
    .bind(node)
    .fetch_one(&pool)
    .await
    .expect("copy_of");
    let port = url
        .rsplit(':')
        .next()
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("copy_of: node url {url}"));
    Copy {
        namespace,
        database,
        port,
    }
}

fn shard_of(doc_id: &str) -> i32 {
    (hkey(doc_id) % 2) as i32
}

fn doc(doc_id: &str, heading: &str, body: &str) -> Doc {
    Doc {
        doc_id: doc_id.to_string(),
        git_path: format!("docs/{doc_id}.md"),
        title: format!("Title {doc_id}"),
        indexed_sha: "sha".to_string(),
        heading: heading.to_string(),
        body: body.to_string(),
        extra_headings: Vec::new(),
        mention: MENTION.to_string(),
        remove: false,
    }
}

fn doc_blocks(doc_id: &str, title: &str, blocks: &[(&str, &str, &str)]) -> Doc {
    let (first, rest) = blocks.split_first().expect("heading");
    assert_eq!(first.0, "h1");
    Doc {
        doc_id: doc_id.to_string(),
        git_path: format!("docs/{doc_id}.md"),
        title: title.to_string(),
        indexed_sha: "sha".to_string(),
        heading: first.1.to_string(),
        body: first.2.to_string(),
        extra_headings: rest
            .iter()
            .map(|(block_id, text, body)| HeadingBlock {
                block_id: (*block_id).to_string(),
                text: (*text).to_string(),
                body: (*body).to_string(),
            })
            .collect(),
        mention: MENTION.to_string(),
        remove: false,
    }
}

fn config() -> Config {
    let mut config = Config::from_env();
    config.lease = Duration::from_secs(120);
    config.renew = Duration::from_secs(30);
    config.probe = Duration::from_secs(60);
    config.speculative = Speculative::Hedge;
    config.retain_log = false;
    config
}

async fn wait_search(
    env: &Env,
    words: &str,
    doc_id: Option<&str>,
    min_commit: Option<i64>,
) -> venus_graph::SearchOut {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let out = search(
            &env.router,
            Some(&env.layout),
            &env.ws,
            words,
            10,
            0,
            doc_id,
            min_commit,
            None,
        )
        .await
        .expect("search");
        if out.hits.len() >= 2 {
            return out;
        }
        assert!(Instant::now() < deadline, "search {out:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The router's map is a cache that Postgres tells it to reload, 200 ms after
/// the last change: `settle` says the writer caught up, not that the router
/// knows. `pack_lag` marks a shard's copies `lagging` and catches them up
/// again in under 100 ms, and `settle` returns while the router still holds
/// the `lagging` map, so the next read of that shard answers `behind`. Wait
/// until the next read of `set` has a copy to go to.
async fn wait_served(env: &Env, set: &str, why: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let nodes = env.router.candidate_nodes(set).await;
        if !nodes.is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{why} router {set} nodes={nodes:?} map={:?}",
            map_rows(&env.pg).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn settle(env: &Env) {
    settle_layout(&env.layout, &env.ws).await
}

async fn settle_layout(layout: &surrealastic::Layout, ws: &str) {
    for shard in 0..2 {
        let set = shard_set_id(&db_id(ws), LAYOUT_EPOCH, shard);
        let _ = layout.catch_up(&set).await;
    }
    let _ = layout.catch_up(&commit_set_id(ws)).await;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if layout
            .lag()
            .await
            .map(|rows| rows.iter().all(|row| row.behind == 0))
            .unwrap_or(false)
        {
            return;
        }
        assert!(Instant::now() < deadline, "settle");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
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

async fn applied(pg: &str, set_id: &str, node: &str) -> i64 {
    let pool = sqlx::PgPool::connect(pg).await.expect("applied");
    sqlx::query_scalar("SELECT applied_lsn FROM repl_copy WHERE set_id = $1 AND node_id = $2")
        .bind(set_id)
        .bind(node)
        .fetch_one(&pool)
        .await
        .expect("applied")
}

async fn map_rows(pg: &str) -> Vec<String> {
    let pool = sqlx::PgPool::connect(pg).await.expect("map");
    let mut rows = sqlx::query_as::<_, (String, String, String, i64)>(
        "SELECT set_id, node_id, state, applied_lsn FROM repl_copy ORDER BY 1, 2",
    )
    .fetch_all(&pool)
    .await
    .expect("map")
    .into_iter()
    .map(|(set, node, state, lsn)| format!("{set}:{node}:{state}:{lsn}"))
    .collect::<Vec<_>>();
    let nodes = sqlx::query_as::<_, (String, String, String)>(
        "SELECT node_id, url, state FROM repl_node ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .expect("map");
    rows.extend(
        nodes
            .into_iter()
            .map(|(id, url, state)| format!("node:{id}:{url}:{state}")),
    );
    rows
}

/// Map state, URLs, and membership without `applied_lsn`, which the background
/// position sweep rewrites on its own cadence.
async fn map_membership(pg: &str) -> Vec<String> {
    let pool = sqlx::PgPool::connect(pg).await.expect("map");
    let mut rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT set_id, node_id, state FROM repl_copy ORDER BY 1, 2",
    )
    .fetch_all(&pool)
    .await
    .expect("map")
    .into_iter()
    .map(|(set, node, state)| format!("{set}:{node}:{state}"))
    .collect::<Vec<_>>();
    let nodes = sqlx::query_as::<_, (String, String, String)>(
        "SELECT node_id, url, state FROM repl_node ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .expect("map");
    rows.extend(
        nodes
            .into_iter()
            .map(|(id, url, state)| format!("node:{id}:{url}:{state}")),
    );
    rows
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
        let name = format!("venus-query-pg-{}", std::process::id());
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

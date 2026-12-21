//! ss-cluster step-graph-copies.
//! `cargo test -p venus-graph --test graph_copies --features fault` with profile `graph` up.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use surrealastic::{
    homes, Cluster, Config, Fault, Health, Layout, Member, Monitor, NodeState, Router,
    SnapshotStage,
};
use venus_graph::{
    commit_set_id, db_id, ensure_wiki, graph_database, lease_name, migrate_allocation,
    open_writer_with, project, search, serve, set_graph_copies, set_node_url, Doc, GraphOwner,
};

const MENTION: &str = "11111111-1111-4111-8111-111111111111";
const SHARED: &str = "graphcopyword";
/// Graph nodes: :28730 is node 0, :28734 node 4, :28735 node 5.
const G0: (&str, u16, &str) = ("0", 28730, "surreal-graph");
const G4: (&str, u16, &str) = ("4", 28734, "surreal-graph-1");
const G5: (&str, u16, &str) = ("5", 28735, "surreal-graph-2");

struct Env {
    pool: sqlx::PgPool,
    cluster: Cluster,
    router: Router,
    ws: String,
    /// The current writer. A spawned write holds an `Arc` of it, so the
    /// `&'static Layout` casts this file used (sound only while nothing
    /// replaced the slot under them) are gone (scale-audit L20).
    layout: tokio::sync::Mutex<Option<Arc<Layout>>>,
    owner: tokio::sync::Mutex<Arc<GraphOwner>>,
    reruns: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<(String, Vec<String>)>>,
    rerun_tx: tokio::sync::mpsc::UnboundedSender<(String, Vec<String>)>,
    holders: std::sync::atomic::AtomicU32,
    jobs: std::sync::atomic::AtomicU32,
    bodies: Mutex<std::collections::HashMap<String, Vec<Doc>>>,
}

/// The tests run one at a time: they stop, pause, and wipe shared containers.
/// Which one runs first is the scheduler's, so no test waits on the pool's
/// health (another workspace's `failed` copy is not its business): each waits
/// on its own set (`wait_health`), and each leaves the nodes `up` in Postgres.
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One test: the scenarios stop, pause, and wipe shared containers, so they
/// run in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn graph_copies_live() {
    let _guard = TEST_LOCK.lock().await;
    let env = build_env().await;
    joining_copies_do_not_form_the_quorum(&env).await;
    takeover_misses_node_0_while_joining_copies_are_empty(&env).await;
    ack_follows_the_copies(&env).await;
    let watch = Cluster::connect(&world().pg, config()).await.expect("monitor cluster");
    let monitor = Monitor::start(watch, "graph-monitor").await.expect("monitor");
    wait_for("monitor", Duration::from_secs(15), || async { monitor.holds() }).await;
    majority_ack(&env).await;
    fresh_read(&env).await;
    short_of_ack(&env).await;
    no_lost_ack(&env).await;
    resent_until_ack(&env).await;
    unacked_tip_propagates_on_takeover(&env).await;
    divergent(&env).await;
    quorum_wait(&env).await;
    quorum_fill_wait(&env).await;
    quorum_read_set(&env).await;
    refused_body_with_lost_replies(&env).await;
    a_silent_survivor_is_quarantined(&env).await;
    // Every container runs again, but the last scenarios stopped or paused
    // :28734 and :28735 long enough for `suspect` and `down`. The monitor's
    // next good probe writes `up`, and it must land before the monitor is shut
    // down: the next test opens its writer and reads on those rows.
    wait_for("nodes 4 and 5 up", Duration::from_secs(15), || async {
        node_state(&env, G4.0).await == "up" && node_state(&env, G5.0).await == "up"
    })
    .await;
    monitor.shutdown().await;
}

/// H19: a `divergent` reply on a 3-copy `ack 2` graph set marks the copy
/// `failed` and dispatches the rebuild off the write path, so `Writer::write`
/// returns as soon as the two healthy copies commit even while the rebuild
/// snapshot is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn divergent_reply_does_not_block_write() {
    let _guard = TEST_LOCK.lock().await;
    let env = build_env_with("h19").await;
    let set = commit_set_id(&env.ws);
    let head = position(&env, G0).await.0;

    // Make G5 hold an unacked divergent tip at head + 1 under the old fence.
    env.cluster.set_fault(&set, G0.0, Some(Fault::DropConnection));
    env.cluster.set_fault(&set, G4.0, Some(Fault::DropConnection));
    let job = format!(
        "job-h19-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("h19-divergent", &next_ids(&env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let stuck = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        let job = job.clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    wait_for(
        "H19: :28735 alone holds the divergent entry",
        Duration::from_secs(15),
        || async { position(&env, G5).await.0 == head + 1 },
    )
    .await;
    stuck.abort();
    let _ = stuck.await;

    let paused = pause(&[G5.2]);
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    tokio::time::sleep(Duration::from_millis(500)).await;
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");
    env.cluster.set_fault(&set, G0.0, None);
    env.cluster.set_fault(&set, G4.0, None);
    take_over(&env).await;
    let lsn1 = write(&env, "h19-after-takeover").await;
    assert_eq!(lsn1, head + 1, "H19: new writer reused head + 1");
    drop(paused);

    // Hold the rebuild snapshot at L0 so an inline rebuild would block the write.
    env.cluster.hold_snapshot_at(Some(SnapshotStage::L0));
    // Hold G4's send briefly so G5's `divergent` reply is guaranteed to arrive
    // before `ack` (2 of 3) is satisfied.
    env.cluster.set_fault(&set, G4.0, Some(Fault::HoldSend));
    let release_g4 = {
        let cluster = env.cluster.clone();
        let set = set.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cluster.set_fault(&set, G4.0, None);
        })
    };

    let started = Instant::now();
    let lsn = tokio::time::timeout(
        Duration::from_secs(2),
        write(&env, "h19-divergent-nonblocking"),
    )
    .await
    .expect("H19: write blocked on inline rebuild while snapshot was held");
    let _ = release_g4.await;
    let elapsed = started.elapsed();
    eprintln!("H19: write returned lsn={lsn} in {elapsed:?} while rebuild held at L0");
    assert_eq!(lsn, lsn1 + 1, "H19: write committed next lsn");

    let (state, reason) = copy_row_of(&env, &set, G5.0).await;
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("failed", Some("divergent")),
        "H19: divergent copy must be marked failed/divergent before write returns"
    );

    // Release the held snapshot and confirm the background rebuild finishes.
    env.cluster.hold_snapshot_at(None);
    wait_for(
        "H19: rebuild completes once snapshot hold is released",
        Duration::from_secs(60),
        || async {
            graph_states(&env).await == vec!["in_sync"; 3] && position(&env, G5).await.0 >= lsn
        },
    )
    .await;
}

/// H9 (D10): `serve(a)` then `serve(b)` for one workspace; drop A and expire
/// the lease; within 15 s `repl_lease.holder` is B and `project` on B's layout
/// commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn serve_reclaims_writer_lease() {
    let _guard = TEST_LOCK.lock().await;
    let world = world();
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    let ws = format!("h9reclaim{}", std::process::id());
    let list = vec![ws.clone()];
    let a = serve(&world.pg, &list, "h9-holder-a", config())
        .await
        .expect("serve a");
    assert!(a.layouts[0].is_some(), "H9: A holds the writer lease");

    let mut b = serve(&world.pg, &list, "h9-holder-b", config())
        .await
        .expect("serve b");
    assert!(b.layouts[0].is_none(), "H9: B starts as standby");

    drop(a);
    let cluster = Cluster::connect(&world.pg, config())
        .await
        .expect("cluster");
    cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");

    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        b.reconcile_layouts().await;
        if b.layouts[0].is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "H9: B did not reclaim writer lease within 15 s"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    let holder: String = sqlx::query_scalar("SELECT holder FROM repl_lease WHERE name = $1")
        .bind(lease_name(&ws))
        .fetch_one(&pool)
        .await
        .expect("lease row");
    assert_eq!(holder, "h9-holder-b", "H9: repl_lease.holder must be B");

    let docs = docs_for("h9-reclaimed-write", &["h9doc1".to_string()]);
    let lsn = project(b.layouts[0].as_ref().unwrap(), "job-h9-reclaim", &docs)
        .await
        .expect("H9: project on B's layout commits");
    assert!(lsn >= 1, "H9: committed lsn >= 1");
}

/// H9 (D11): with only one of three graph copies reachable, `serve` returns
/// and `search` answers within one lease while the graph quorum is out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn serve_returns_and_search_answers_without_graph_quorum() {
    let _guard = TEST_LOCK.lock().await;
    let env = build_env_with("h9q").await;
    let lsn = write(&env, "h9quorumword").await;
    wait_for(
        "H9: search sees seed before outage",
        Duration::from_secs(30),
        || async {
            search(
                &env.router,
                None,
                &env.ws,
                "h9quorumword",
                10,
                0,
                None,
                Some(lsn),
                None,
            )
            .await
            .map(|out| !out.hits.is_empty())
            .unwrap_or(false)
        },
    )
    .await;

    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    let stopped = stop(&[G4.2, G5.2]);
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");

    let cfg = config();
    let lease_budget = cfg.lease;
    let started = Instant::now();
    let served = tokio::time::timeout(
        lease_budget,
        serve(
            &world().pg,
            std::slice::from_ref(&env.ws),
            "h9-quorum-holder",
            cfg,
        ),
    )
    .await
    .expect("H9: serve must return within one lease when graph quorum is out")
    .expect("H9: serve ok");
    assert!(
        served.layouts[0].is_some(),
        "H9: serve must open the workspace layout with quorum_pending"
    );

    let out = tokio::time::timeout(
        lease_budget
            .saturating_sub(started.elapsed())
            .max(Duration::from_secs(2)),
        search(
            &served.router,
            None,
            &env.ws,
            "h9quorumword",
            10,
            0,
            None,
            None,
            None,
        ),
    )
    .await
    .expect("H9: search timed out while graph quorum is out")
    .expect("H9: search ok");
    assert!(
        !out.hits.is_empty(),
        "H9: search must answer from surviving copies while graph quorum is out"
    );

    // :28734 and :28735 come back while `served`'s monitor still probes, so it
    // writes them `up` again. It had marked them `down`, and nothing else
    // does: a later test opens its writer and reads on those rows (the claim
    // dials no `down` node), and its set never reads Green while they are.
    drop(stopped);
    wait_port(G4.1);
    wait_port(G5.1);
    wait_for(
        "H9: nodes 4 and 5 up again",
        Duration::from_secs(15),
        || async { node_state(&env, G4.0).await == "up" && node_state(&env, G5.0).await == "up" },
    )
    .await;
    drop(served);
}

/// scale-audit L3: a supervisor stops `serve` with SIGTERM, which must end the
/// process through the exit path Ctrl-C takes, and that path gives the leases
/// up at once: within 2 s of the signal `repl_lease.lease_until` is past for
/// `monitor` and for `writer:{ws}`, so a stand-by takes them on its next try,
/// not one lease (10 s) later. The real binary is run, so the signal reaches
/// `main`; this is about the lease rows, not about a second `serve`. It is
/// signalled once its loop runs (`venus-graph serve: ready`): `serve` takes
/// the leases before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn serve_releases_leases_on_sigterm() {
    // A hyphenated UUID: the binary's start-up refuses any other shape.
    const WS: &str = "33333333-3333-4333-8333-333333333333";
    const READY: &str = "venus-graph serve: ready";
    const BOUND: Duration = Duration::from_secs(2);
    let _guard = TEST_LOCK.lock().await;
    let world = world();
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    // `holder_name` adds the host, the pid and the start time to the configured
    // name: the child's rows are the ones whose holder starts with it.
    let head = format!("l3-sigterm-{}", std::process::id());
    let mut child = Command::new(env!("CARGO_BIN_EXE_venus-graph"))
        .arg("serve")
        .env("DATABASE_URL", &world.pg)
        .env("VENUS_GRAPH_WORKSPACES", WS)
        .env("VENUS_GRAPH_HOLDER", &head)
        .env("REPL_LEASE_MS", "10000")
        .env("REPL_RENEW_MS", "3000")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn venus-graph serve");
    // The child's stderr, read as it comes: the ready line is waited for, and
    // the text goes into every failure's message.
    let stderr = Arc::new(Mutex::new(String::new()));
    let pipe = child.stderr.take().expect("stderr");
    {
        let stderr = Arc::clone(&stderr);
        thread::spawn(move || {
            use std::io::Read;
            let mut pipe = pipe;
            let mut buf = [0u8; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => stderr
                        .lock()
                        .expect("stderr")
                        .push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
        });
    }
    let text = || stderr.lock().expect("stderr").clone();
    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let leases = [surrealastic::MONITOR_LEASE.to_string(), lease_name(WS)];
    // Before scale-audit L3 nothing listened for a stop until the loop ran,
    // while `serve` takes the leases first. A binary from before it prints no
    // line and gets the whole wait (more than one lease) to leave `serve`, so
    // that it fails below on the leases, not on the line.
    let _ = wait_while_running(&mut child, &stderr, Duration::from_secs(30), || async {
        text().contains(READY)
    })
    .await
    .unwrap_or_else(|ended| panic!("{ended}"));
    for name in &leases {
        let held = wait_while_running(&mut child, &stderr, Duration::from_secs(30), || async {
            lease_row(&pool, name)
                .await
                .is_some_and(|(holder, _, _)| holder.starts_with(&head))
        })
        .await
        .unwrap_or_else(|ended| panic!("{ended}"));
        if !held {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "L3: venus-graph serve did not take lease {name} within 30 s; rows:\n{}stderr:\n{}",
                rows_of(&pool, &leases).await,
                text()
            );
        }
    }

    let signalled = Instant::now();
    let pid = child.id().to_string();
    let killed = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("kill -TERM");
    assert!(killed.success(), "kill -TERM {pid}: {killed:?}");
    if let Err(after) = wait_for_result(BOUND, || leases_past(&pool, &leases)).await {
        // For the record: how long the lease outlived the signal, and how the
        // child ended.
        let ran_out = wait_for_result(Duration::from_secs(15), || leases_past(&pool, &leases))
            .await
            .ok()
            .map(|()| signalled.elapsed());
        let status = child_exit(&mut child, Duration::from_secs(5)).await;
        let _ = child.kill();
        let _ = child.wait();
        let rows = rows_of(&pool, &leases).await;
        panic!(
            "L3: leases not given up within {after:?} of SIGTERM: {rows}ran out: {ran_out:?} \
             after the signal; child: {}; stderr:\n{}",
            status_text(status),
            text()
        );
    }
    let status = child_exit(&mut child, Duration::from_secs(10))
        .await
        .unwrap_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "L3: venus-graph serve did not exit within 10 s of SIGTERM; stderr:\n{}",
                text()
            );
        });
    eprintln!("venus-graph serve stderr:\n{}", text());
    assert_eq!(
        status.code(),
        Some(0),
        "L3: SIGTERM ends `serve` through its exit path, not by the signal: {status:?}"
    );
}

/// Polls `check` every 100 ms for `within` while the child runs. `Ok(true)`
/// once it held, `Ok(false)` when the wait ran out, `Err` with how the child
/// ended and what it printed once it exited first.
async fn wait_while_running<F, Fut>(
    child: &mut std::process::Child,
    stderr: &Mutex<String>,
    within: Duration,
    mut check: F,
) -> Result<bool, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + within;
    loop {
        if check().await {
            return Ok(true);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "L3: venus-graph serve exited early: {status}; stderr:\n{}",
                stderr.lock().expect("stderr")
            ));
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `repl_lease` row of `name`: the holder, whether `lease_until` is past, and
/// how many seconds it is ahead of `now()` (`None` at `-infinity`).
async fn lease_row(pool: &sqlx::PgPool, name: &str) -> Option<(String, bool, Option<f64>)> {
    sqlx::query_as::<_, (String, bool, Option<f64>)>(
        "SELECT holder, lease_until < now(),
                CASE WHEN lease_until > '-infinity'
                     THEN EXTRACT(EPOCH FROM (lease_until - now()))::float8 END
         FROM repl_lease WHERE name = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
    .expect("lease row")
}

/// `true` once every named lease's `lease_until` is past: given up
/// (`release_lease`, `Cluster::expire_lease`) or run out.
async fn leases_past(pool: &sqlx::PgPool, names: &[String]) -> bool {
    for name in names {
        if !lease_row(pool, name).await.is_some_and(|(_, past, _)| past) {
            return false;
        }
    }
    true
}

/// The named lease rows, one per line, for a failure's message.
async fn rows_of(pool: &sqlx::PgPool, names: &[String]) -> String {
    let mut rows = String::new();
    for name in names {
        rows.push_str(&format!("{name}: {:?}\n", lease_row(pool, name).await));
    }
    rows
}

/// The child's exit status once it has exited, polled every 100 ms for
/// `within`; `None` while it keeps running.
async fn child_exit(
    child: &mut std::process::Child,
    within: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        let status = child
            .try_wait()
            .unwrap_or_else(|err| panic!("venus-graph serve: try_wait: {err}"));
        if status.is_some() {
            return status;
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn status_text(status: Option<std::process::ExitStatus>) -> String {
    match status {
        None => "still running".to_string(),
        Some(status) => format!("{status} (code {:?})", status.code()),
    }
}

async fn build_env() -> Env {
    build_env_with("").await
}

async fn build_env_with(tag: &str) -> Env {
    let world = world();
    let ws = format!("gcp{}{tag}", std::process::id());
    wait_sql(&world.pg).await;
    migrate_allocation(&world.pg).await.expect("migrate");
    set_node_url(&world.pg, "0", "http://127.0.0.1:28730")
        .await
        .expect("graph url");
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let cluster = Cluster::connect(&world.pg, config()).await.expect("cluster");
    let (rerun_tx, reruns) = tokio::sync::mpsc::unbounded_channel();
    let router = Router::start(cluster.clone()).await.expect("router");
    let pool = sqlx::PgPool::connect(&world.pg).await.expect("pool");
    let env = Env {
        pool,
        cluster,
        router,
        ws,
        layout: tokio::sync::Mutex::new(None),
        owner: tokio::sync::Mutex::new(Arc::new(GraphOwner::default())),
        reruns: tokio::sync::Mutex::new(reruns),
        rerun_tx,
        holders: std::sync::atomic::AtomicU32::new(0),
        jobs: std::sync::atomic::AtomicU32::new(0),
        bodies: Mutex::new(std::collections::HashMap::new()),
    };
    take_over(&env).await;
    write(&env, "seed").await;
    // Graph copies 2 and 3 join the history on :28730 (snapshot, then
    // catch-up); `copies` go to 3 first and `ack` follows to 2 once two
    // copies are `in_sync` (audit D14), so no write waits for the join.
    set_graph_copies(&world.pg, &env.ws, 3)
        .await
        .expect("graph copies");
    assert_eq!(
        policy(&env).await,
        (3, 1),
        "graph set policy: copies first, ack follows"
    );
    wait_for(
        "graph copies in_sync and ack 2",
        Duration::from_secs(60),
        || async { graph_states(&env).await == vec!["in_sync"; 3] && policy(&env).await.1 == 2 },
    )
    .await;
    // Green: the three copies are `in_sync` on nodes Postgres says are `up`,
    // the rows the writer's claim and the router's reads go by.
    wait_health(&env, Health::Green, Duration::from_secs(10)).await;
    write(&env, "joined").await;
    env
}

fn config() -> Config {
    let mut config = Config::from_env();
    config.lease = Duration::from_secs(10);
    config.renew = Duration::from_secs(3);
    config.probe = Duration::from_secs(1);
    config.down = Duration::from_secs(3);
    // No fourth graph node exists, so no replacement could be placed anyway.
    config.reallocate_delay = Duration::from_secs(3600);
    config.map_reload = Duration::from_secs(2);
    config.retain_log = false;
    config.verify = Duration::ZERO;
    config
}

/// Drop the current writer, expire its lease, and open a new one under a new
/// holder, so the fence moves.
async fn take_over(env: &Env) {
    let mut slot = env.layout.lock().await;
    if let Some(old) = slot.take() {
        drop(old);
        env.cluster
            .expire_lease(&lease_name(&env.ws))
            .await
            .expect("expire lease");
    }
    let n = env.holders.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let owner = Arc::new(GraphOwner::with_rerun(env.rerun_tx.clone()));
    *env.owner.lock().await = Arc::clone(&owner);
    let layout = open_writer_with(&env.cluster, &env.ws, &format!("graph-writer-{n}"), owner)
        .await
        .expect("open")
        .expect("lease");
    *slot = Some(Arc::new(layout));
}

/// Majority ack: with :28735 stopped, entries ack on :28730 and :28734
/// (yellow). With :28734 stopped too, writes wait and reads still answer from
/// :28730 (red). Both back: the waiting write returns and the set is green.
async fn majority_ack(env: &Env) {
    let stopped5 = stop(&[G5.2]);
    let lsn = tokio::time::timeout(Duration::from_secs(15), write(env, "two-of-three"))
        .await
        .expect("Majority ack: the write waited with two copies up");
    assert!(position(env, G0).await.0 >= lsn, "Majority ack: :28730 did not ack {lsn}");
    assert!(position(env, G4).await.0 >= lsn, "Majority ack: :28734 did not ack {lsn}");
    wait_health(env, Health::Yellow, Duration::from_secs(15)).await;
    let stopped4 = stop(&[G4.2]);
    let pending = tokio::spawn({
        let docs = docs_for("one-of-three", &next_ids(env));
        let job = format!("job-one-of-three-{}", env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        async move { project(&layout, &job, &docs).await }
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!pending.is_finished(), "Majority ack: a write acked on one copy of three");
    let read = env
        .router
        .read_set(&commit_set_id(&env.ws), "SELECT VALUE id FROM page LIMIT 1", None, None, Duration::from_secs(2))
        .await;
    assert!(read.is_ok(), "Majority ack: reads stopped with one copy: {read:?}");
    wait_health(env, Health::Red, Duration::from_secs(15)).await;
    drop(stopped4);
    wait_port(G4.1);
    let lsn = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .expect("Majority ack: the waiting write never returned")
        .unwrap()
        .expect("Majority ack: waiting write");
    assert!(position(env, G4).await.0 >= lsn);
    drop(stopped5);
    wait_port(G5.1);
    wait_for("Majority ack: green again", Duration::from_secs(60), || async {
        graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
    wait_health(env, Health::Green, Duration::from_secs(10)).await;
}

/// Fresh read: :28735 holds every send, so it stays behind. A read with
/// `min_lsn` of the last acked entry never returns from it. Once it caught up
/// and all three copies are up, the same read is served from each of the three
/// (scale-audit L20).
async fn fresh_read(env: &Env) {
    let set = commit_set_id(&env.ws);
    env.cluster.set_fault(&set, G5.0, Some(Fault::HoldSend));
    let lsn = write(env, "fresh").await;
    assert!(position(env, G5).await.0 < lsn, "Fresh read: :28735 is not behind");
    for _ in 0..40 {
        let text = env
            .router
            .read_set(&set, "SELECT VALUE applied_lsn FROM _repl:state", None, Some(lsn), Duration::from_secs(2))
            .await
            .map(|value| value.to_string())
            .expect("Fresh read");
        let seen = leading_number(&text);
        assert!(seen >= lsn, "Fresh read: answered at {seen}, below {lsn}: {text}");
    }
    env.cluster.set_fault(&set, G5.0, None);
    wait_for("Fresh read: :28735 caught up", Duration::from_secs(30), || async {
        position(env, G5).await.0 >= lsn && graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
    // All three copies up and `in_sync`: forty fresh reads, and every copy
    // serves some of them.
    wait_for(
        "Fresh read: the router sees three candidates",
        Duration::from_secs(10),
        || async { env.router.candidate_nodes(&set).await.len() == 3 },
    )
    .await;
    env.router.testing_reset().await;
    for _ in 0..40 {
        let text = env
            .router
            .read_set(
                &set,
                "SELECT VALUE applied_lsn FROM _repl:state",
                None,
                Some(lsn),
                Duration::from_secs(2),
            )
            .await
            .map(|value| value.to_string())
            .expect("Fresh read: all three up");
        let seen = leading_number(&text);
        assert!(
            seen >= lsn,
            "Fresh read: all three up: answered at {seen}, below {lsn}: {text}"
        );
    }
    let hits = env.router.node_hits().await;
    for node in [G0, G4, G5] {
        assert!(
            hits.get(node.0).copied().unwrap_or(0) > 0,
            "Fresh read: {} served none of the forty reads: {hits:?}",
            node.1
        );
    }
}

/// Short of ack: `ack` 2, :28735 down, :28734 refuses the body. :28730 keeps
/// it, :28734 is rebuilt from it, and the call returns `Ok` at the same lsn
/// with the entry on two copies. `lost` is not called.
async fn short_of_ack(env: &Env) {
    let set = commit_set_id(&env.ws);
    let lost_before = env.owner.lock().await.lost_jobs().len();
    let stopped5 = stop(&[G5.2]);
    env.cluster.set_fault(&set, G4.0, Some(Fault::RejectEntry));
    let head = position(env, G0).await.0;
    let lsn = tokio::time::timeout(Duration::from_secs(60), write(env, "refused"))
        .await
        .expect("Short of ack: the call never returned");
    env.cluster.set_fault(&set, G4.0, None);
    assert_eq!(lsn, head + 1, "Short of ack: the entry moved to another lsn");
    assert!(position(env, G0).await.0 >= lsn, "Short of ack: :28730 lost the entry");
    assert!(position(env, G4).await.0 >= lsn, "Short of ack: :28734 was not rebuilt");
    assert_eq!(tag_at(env, G0, lsn).await, tag_at(env, G4, lsn).await, "Short of ack: copies differ at {lsn}");
    assert_eq!(env.owner.lock().await.lost_jobs().len(), lost_before, "Short of ack: lost was called");
    drop(stopped5);
    wait_port(G5.1);
    wait_for("Short of ack: all in_sync", Duration::from_secs(60), || async {
        graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
}

/// No lost ack: an entry acked on two copies, then one of them wiped. The
/// takeover waits for the silent third copy (D15, review C2: one row and an
/// empty copy are no majority of three), so :28735 comes back while it
/// waits. Then the entry is on the reference and on the rebuilt copy, and the
/// rebuilt copy's graph came through the snapshot import: the `page`,
/// `heading` and `mention` rows and the `contains` and `mentions` edges of
/// the acked job's documents are on all three copies (scale-audit L20).
async fn no_lost_ack(env: &Env) {
    let stopped5 = stop(&[G5.2]);
    let pages_before = page_count(env, G0).await;
    let acked = next_ids(env);
    let lsn = write(env, "acked").await;
    let tag = tag_at(env, G0, lsn).await;
    let pages = page_count(env, G0).await;
    assert_eq!(
        pages,
        pages_before + acked.len() as i64,
        "No lost ack: the acked job's pages on :28730"
    );
    wipe(env, G4).await;
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");
    let n = env
        .holders
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let owner = Arc::new(GraphOwner::with_rerun(env.rerun_tx.clone()));
    *env.owner.lock().await = Arc::clone(&owner);
    let claim = tokio::spawn({
        let cluster = env.cluster.clone();
        let ws = env.ws.clone();
        async move { open_writer_with(&cluster, &ws, &format!("graph-writer-{n}"), owner).await }
    });
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !claim.is_finished(),
        "No lost ack: the takeover formed a majority without :28735"
    );
    drop(stopped5);
    wait_port(G5.1);
    let layout = tokio::time::timeout(Duration::from_secs(60), claim)
        .await
        .expect("No lost ack: the takeover never returned")
        .unwrap()
        .expect("No lost ack: open")
        .expect("No lost ack: lease");
    *env.layout.lock().await = Some(Arc::new(layout));
    wait_for("No lost ack: rebuilt", Duration::from_secs(60), || async {
        graph_states(env).await == vec!["in_sync"; 3] && position(env, G4).await.0 >= lsn
    })
    .await;
    for node in [G0, G4, G5] {
        assert_eq!(tag_at(env, node, lsn).await, tag, "No lost ack: {} lacks the acked entry", node.1);
    }
    for node in [G0, G4, G5] {
        for doc in &acked {
            let rows = graph_rows_of(env, node, doc).await;
            assert!(
                rows.pages == pages
                    && rows.headings == pages
                    && rows.mentions == pages
                    && rows.contains_edges == pages
                    && rows.mentions_edges == pages,
                "No lost ack: {} holds {} pages, {} headings, {} mentions, {} contains and {} mentions edges; :28730 holds {pages} of each (import errors are ignored, so only the rows tell)",
                node.1,
                rows.pages,
                rows.headings,
                rows.mentions,
                rows.contains_edges,
                rows.mentions_edges
            );
            assert!(
                rows.contains && rows.mentioned,
                "No lost ack: {} lost the edges of {doc}: page ->contains->heading {} , heading ->mentions->mention {}",
                node.1,
                rows.contains,
                rows.mentioned
            );
        }
    }
}

/// Resent until ack: :28730 is cut off, :28734's reply is dropped after it
/// applied, and :28735 is down, so no copy confirms the entry. That outcome
/// is unknown, not "nobody committed": the lsn stays occupied and the call
/// returns `Ok` only once the resend put the same body on :28730 too. Both
/// hold that one body at the lsn, and the next body takes the next lsn.
async fn resent_until_ack(env: &Env) {
    let set = commit_set_id(&env.ws);
    let stopped5 = stop(&[G5.2]);
    let head = position(env, G0).await.0;
    let lsn = head + 1;
    let job = format!(
        "job-resent-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("resent", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    env.cluster
        .set_fault(&set, G0.0, Some(Fault::DropConnection));
    env.cluster
        .set_fault(&set, G4.0, Some(Fault::DropReplyOnce));
    let call = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        let job = job.clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    wait_for(
        "Resent until ack: :28734 applied the entry",
        Duration::from_secs(15),
        || async { position(env, G4).await.0 == lsn },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        position(env, G0).await.0,
        head,
        "Resent until ack: :28730 was reached"
    );
    if call.is_finished() {
        let out = call.await.unwrap();
        panic!("Resent until ack: the call returned {out:?} while only :28734 held {lsn}");
    }
    env.cluster.set_fault(&set, G0.0, None);
    let got = tokio::time::timeout(Duration::from_secs(30), call)
        .await
        .expect("Resent until ack: the call never returned")
        .unwrap()
        .expect("Resent until ack: the write failed");
    assert_eq!(got, lsn, "Resent until ack: the entry took another lsn");
    for node in [G0, G4] {
        assert_eq!(
            tag_at(env, node, lsn).await,
            job,
            "Resent until ack: {} lacks the entry",
            node.1
        );
    }
    assert_eq!(
        log_body(env, G0, lsn).await,
        log_body(env, G4, lsn).await,
        "Resent until ack: the copies hold different bodies at {lsn}"
    );
    env.cluster.set_fault(&set, G4.0, None);
    drop(stopped5);
    wait_port(G5.1);
    wait_for(
        "Resent until ack: all in_sync",
        Duration::from_secs(60),
        || async {
            graph_states(env).await == vec!["in_sync"; 3] && position(env, G5).await.0 >= lsn
        },
    )
    .await;
    let next = write(env, "after-resent").await;
    assert_eq!(
        next,
        lsn + 1,
        "Resent until ack: the next body took the lsn a copy already holds"
    );
    assert_ne!(
        log_body(env, G0, next).await,
        log_body(env, G0, lsn).await,
        "Resent until ack: the next write stored the first body"
    );
}

/// scale-audit L20 (review M4, M25; C1's `finish`): an entry the old writer
/// never saw acked is the tip of the majority reference at a takeover. With
/// :28734 and :28735 cut off, one entry lands on :28730 alone and the call
/// waits for a second copy. The old writer goes; the new one's claim reads
/// :28730 at head + 1 and the other two at head: :28730 is the reference and
/// its tip is the head. One copy at the head is short of `ack` 2, so the
/// claim fills :28734 and :28735 from :28730 before it returns. The next
/// write takes head + 2, the entry is on all three copies with one body, and
/// `lost` was not called for it.
async fn unacked_tip_propagates_on_takeover(env: &Env) {
    let set = commit_set_id(&env.ws);
    let lost_before = env.owner.lock().await.lost_jobs().len();
    let head = position(env, G0).await.0;
    env.cluster
        .set_fault(&set, G4.0, Some(Fault::DropConnection));
    env.cluster
        .set_fault(&set, G5.0, Some(Fault::DropConnection));
    let job = format!(
        "job-unacked-tip-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("unacked-tip", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let stuck = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        let job = job.clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    wait_for(
        "Tip: :28730 alone holds the entry",
        Duration::from_secs(15),
        || async { position(env, G0).await.0 == head + 1 },
    )
    .await;
    assert!(
        !stuck.is_finished(),
        "Tip: the call returned with one copy of three"
    );
    for node in [G4, G5] {
        assert_eq!(
            position(env, node).await.0,
            head,
            "Tip: {} was reached while cut off",
            node.1
        );
    }
    stuck.abort();
    let _ = stuck.await;
    // The old writer goes before the faults clear, so no resend of its lane
    // lands the entry on a second copy.
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    tokio::time::sleep(Duration::from_millis(500)).await;
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("Tip: expire lease");
    env.cluster.set_fault(&set, G4.0, None);
    env.cluster.set_fault(&set, G5.0, None);
    take_over(env).await;
    // The claim kept the entry as its head, and filled the other two copies
    // from :28730 before it returned.
    assert_eq!(
        position(env, G0).await.0,
        head + 1,
        "Tip: the claim moved the head off the unacked entry"
    );
    for node in [G4, G5] {
        assert_eq!(
            position(env, node).await.0,
            head + 1,
            "Tip: {} was not filled to the reference's tip in the claim",
            node.1
        );
    }
    let next = write(env, "after-unacked-tip").await;
    assert_eq!(
        next,
        head + 2,
        "Tip: the new writer issued the lsn the unacked entry holds"
    );
    let body = log_body(env, G0, head + 1).await;
    for node in [G0, G4, G5] {
        assert_eq!(
            tag_at(env, node, head + 1).await,
            job,
            "Tip: {} lacks the entry",
            node.1
        );
        assert_eq!(
            log_body(env, node, head + 1).await,
            body,
            "Tip: {} holds another body at {}",
            node.1,
            head + 1
        );
    }
    assert_eq!(
        env.owner.lock().await.lost_jobs().len(),
        lost_before,
        "Tip: lost was called for an entry the claim propagated"
    );
    wait_for("Tip: all in_sync", Duration::from_secs(60), || async {
        graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
}

/// Divergent: an entry commits on :28735 only, under the old fence. :28735 is
/// paused, a new writer takes over on :28730 and :28734 and writes one entry.
/// :28735 resumes, replies `divergent`, its job reaches `lost` and is re-run,
/// and :28735 is rebuilt to the reference's position. The reference log does
/// not hold the old body.
async fn divergent(env: &Env) {
    let set = commit_set_id(&env.ws);
    let head = position(env, G0).await.0;
    env.cluster.set_fault(&set, G0.0, Some(Fault::DropConnection));
    env.cluster.set_fault(&set, G4.0, Some(Fault::DropConnection));
    let job = format!("job-divergent-{}", env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let docs = docs_for("divergent", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let stuck = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        let job = job.clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    wait_for("Divergent: :28735 alone holds the entry", Duration::from_secs(15), || async {
        position(env, G5).await.0 == head + 1
    })
    .await;
    stuck.abort();
    let _ = stuck.await;
    let paused = pause(&[G5.2]);
    // The old writer goes before the faults clear: otherwise its resend lands
    // on :28730 and the entry is legitimately acked on two copies.
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    tokio::time::sleep(Duration::from_millis(500)).await;
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");
    env.cluster.set_fault(&set, G0.0, None);
    env.cluster.set_fault(&set, G4.0, None);
    take_over(env).await;
    assert_eq!(position(env, G0).await.0, head, "Divergent: the claim kept the unacked entry");
    let lsn = write(env, "after-takeover").await;
    assert_eq!(lsn, head + 1, "Divergent: the new writer did not reuse the lsn");
    drop(paused);
    // The next entry reaches :28735 on a different fence at head + 1.
    write(env, "after-resume").await;
    let (_, jobs) = tokio::time::timeout(Duration::from_secs(60), async {
        env.reruns.lock().await.recv().await.expect("rerun")
    })
    .await
    .expect("Divergent: lost was not called");
    assert_eq!(jobs, vec![job.clone()], "Divergent: lost got {jobs:?}");
    // scale-audit M22: beside the tag, `lost` received the `doc_id`s the
    // discarded commit named in its `_layout_commit` row.
    let ids: Vec<String> = env.bodies.lock().unwrap()[&job]
        .iter()
        .map(|doc| doc.doc_id.clone())
        .collect();
    assert_eq!(
        env.owner.lock().await.lost_items(),
        ids,
        "Divergent: lost did not get the items of the discarded commit"
    );
    // scale-audit L20: a read that needs the new entry at head + 1 never
    // comes from the divergent copy, whose own entry at that lsn is the
    // discarded one: it leaves the read set, and the copies still in it answer.
    wait_for(
        "Divergent: :28735 leaves the read set",
        Duration::from_secs(10),
        || async {
            !env.router
                .candidate_nodes(&set)
                .await
                .contains(&G5.0.to_string())
        },
    )
    .await;
    env.router.testing_reset().await;
    for _ in 0..20 {
        let text = env
            .router
            .read_set(
                &set,
                "SELECT VALUE applied_lsn FROM _repl:state",
                None,
                Some(lsn),
                Duration::from_secs(2),
            )
            .await
            .map(|value| value.to_string())
            .expect("Divergent: a fresh read with :28735 failed");
        let seen = leading_number(&text);
        assert!(
            seen >= lsn,
            "Divergent: answered at {seen}, below {lsn}: {text}"
        );
    }
    let hits = env.router.node_hits().await;
    assert!(
        hits.get(G5.0).copied().unwrap_or(0) == 0,
        "Divergent: the divergent copy served a read that needs lsn {lsn}: {hits:?}"
    );
    // Before the re-run, no copy of the reference holds the old body.
    assert!(
        !log_tags(env, G0).await.contains(&job),
        "Divergent: the reference holds the old body"
    );
    let docs = env.bodies.lock().unwrap()[&job].clone();
    let rerun = {
        let layout = env.layout.lock().await;
        project(layout.as_ref().unwrap(), &job, &docs).await.expect("Divergent: re-run")
    };
    wait_for("Divergent: :28735 rebuilt to the reference", Duration::from_secs(60), || async {
        position(env, G5).await == position(env, G0).await && position(env, G0).await.0 >= rerun
    })
    .await;
    let tags = log_tags(env, G0).await;
    assert_eq!(tags.iter().filter(|tag| *tag == &job).count(), 1, "Divergent: {tags:?}");
    wait_for("Divergent: all in_sync", Duration::from_secs(30), || async {
        graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
}

/// Quorum wait: :28734 is ahead of :28730 (an entry acked on :28734 and
/// :28735). With only :28730 reachable, a new writer's takeover returns with
/// `quorum_pending` so reads continue, while the first write waits. When
/// :28734 returns, the write completes using :28734's head, the higher of the two.
async fn quorum_wait(env: &Env) {
    let set = commit_set_id(&env.ws);
    env.cluster.set_fault(&set, G0.0, Some(Fault::DropConnection));
    let lsn = write(env, "ahead").await;
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    env.cluster.set_fault(&set, G0.0, None);
    assert!(position(env, G0).await.0 < lsn, "Quorum wait: :28730 is not behind");
    let stopped = stop(&[G4.2, G5.2]);
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");
    let owner = Arc::new(GraphOwner::with_rerun(env.rerun_tx.clone()));
    let layout = tokio::time::timeout(
        Duration::from_secs(15),
        open_writer_with(&env.cluster, &env.ws, "graph-writer-quorum", owner),
    )
    .await
    .expect("Quorum wait: open_writer_with must return with quorum_pending (D11)")
    .expect("Quorum wait: open")
    .expect("Quorum wait: lease");
    *env.layout.lock().await = Some(Arc::new(layout));

    // Reads continue while the graph quorum is out.
    let read = tokio::time::timeout(
        Duration::from_secs(5),
        search(&env.router, None, &env.ws, SHARED, 10, 0, None, None, None),
    )
    .await
    .expect("Quorum wait: read timed out")
    .expect("Quorum wait: read ok");
    assert!(
        !read.hits.is_empty(),
        "Quorum wait: reads must succeed without graph quorum"
    );

    // The first write waits until a majority of graph copies answers.
    let job = format!(
        "job-quorum-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("after-quorum", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let pending_write = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !pending_write.is_finished(),
        "Quorum wait: the first write chose a reference from one copy"
    );

    let mut stopped = stopped;
    let g4 = stopped.0.remove(0);
    let _ = docker(&["start", &g4]);
    wait_port(G4.1);
    let next = tokio::time::timeout(Duration::from_secs(60), pending_write)
        .await
        .expect("Quorum wait: the pending write never returned")
        .unwrap()
        .expect("Quorum wait: write ok");
    assert_eq!(next, lsn + 1, "Quorum wait: the head is not :28734's");
    wait_for(
        "Quorum wait: :28730 filled from :28734",
        Duration::from_secs(30),
        || async { position(env, G0).await.0 >= next },
    )
    .await;
    drop(stopped);
    wait_port(G5.1);
    wait_for("Quorum wait: all in_sync", Duration::from_secs(60), || async {
        graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
}

/// Quorum fill wait (scale-audit H9Q): the fill `resolve_quorum` runs for the
/// copy behind the head is bounded. The `quorum_wait` shape — :28734 alone at
/// the head, :28730 one behind — with both :28734 and :28735 stopped for the
/// pending open, and `HoldSend` parking the entry the fill replays to :28730
/// on its lane, so that fill never ends. The gate must still open within the
/// fill's bound, with a writer line that says what the fill waited for, and
/// once the lane is released the first write acks on :28730 and :28734.
/// Before: the gate stayed closed for as long as the lane was parked, and
/// nothing was printed.
async fn quorum_fill_wait(env: &Env) {
    // `QUORUM_FILL_WAIT` in `surrealastic::writer`.
    const FILL_WAIT: Duration = Duration::from_secs(30);
    let set = commit_set_id(&env.ws);
    env.cluster
        .set_fault(&set, G0.0, Some(Fault::DropConnection));
    let lsn = write(env, "ahead-fill").await;
    // The holders of the entry stop before the old writer goes, and the fault
    // clears only after it: a catch-up the old writer left on :28730's lane
    // (its lanes outlive it) can then neither read the entry nor send it
    // unfaulted, and :28730 stays behind for the new writer.
    let stopped = stop(&[G4.2, G5.2]);
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    tokio::time::sleep(Duration::from_millis(500)).await;
    env.cluster.set_fault(&set, G0.0, None);
    assert!(
        position(env, G0).await.0 < lsn,
        "Quorum fill: :28730 is not behind"
    );
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");
    let owner = Arc::new(GraphOwner::with_rerun(env.rerun_tx.clone()));
    let layout = tokio::time::timeout(
        Duration::from_secs(15),
        open_writer_with(&env.cluster, &env.ws, "graph-writer-fill", owner),
    )
    .await
    .expect("Quorum fill: open_writer_with must return with quorum_pending (D11)")
    .expect("Quorum fill: open")
    .expect("Quorum fill: lease");
    *env.layout.lock().await = Some(Arc::new(layout));
    // Every entry sent to :28730 for this set parks on its lane until this is
    // cleared: the entry the fill replays included. No live entry is issued
    // while the set is pending, so the fill is the first to meet the hold.
    env.cluster.set_fault(&set, G0.0, Some(Fault::HoldSend));

    let job = format!(
        "job-quorum-fill-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("after-quorum-fill", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let pending_write = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !pending_write.is_finished(),
        "Quorum fill: the first write chose a reference from one copy"
    );

    // :28734 back alone: the quorum is read and the fill of :28730 runs; its
    // replay of `lsn` parks on the lane. :28735 stays down, so the fill is the
    // inline one and the write can ack only on :28730 and :28734.
    let mut stopped = stopped;
    let g4 = stopped.0.remove(0);
    let _ = docker(&["start", &g4]);
    wait_port(G4.1);
    wait_for(
        "Quorum fill: the fill's replay parked on :28730",
        Duration::from_secs(30),
        || async { env.cluster.hold_sends(&set, G0.0) >= 1 },
    )
    .await;
    assert!(
        !pending_write.is_finished(),
        "Quorum fill: the write returned while the fill was parked"
    );

    // The gate must open within the fill's bound although the lane is parked.
    let captured = capture_stderr();
    let opened = wait_for_result(FILL_WAIT + Duration::from_secs(10), || async {
        let layout = env.layout.lock().await;
        !layout
            .as_ref()
            .expect("layout")
            .is_quorum_pending(&set)
            .await
    })
    .await;
    let stderr = release_stderr(captured);
    for line in stderr.lines().filter(|line| line.contains("surrealastic:")) {
        eprintln!("H9Q: while the fill was parked: {line}");
    }
    if let Err(waited) = opened {
        let layout = env.layout.lock().await;
        let layout = layout.as_ref().expect("layout");
        for node in [G0, G4, G5] {
            eprintln!(
                "H9Q: {} {:?} at {:?}, catching {}",
                node.0,
                graph_states(env).await,
                position(env, node).await,
                layout.is_catching(&set, node.0).await
            );
        }
        panic!("Quorum fill: the gate did not open within the fill's bound ({waited:?})");
    }
    eprintln!("H9Q: the gate opened with :28730's fill still parked");
    assert!(
        !pending_write.is_finished(),
        "Quorum fill: the write returned without :28730 or :28735"
    );
    let notes: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("quorum fill") && line.contains(&set))
        .collect();
    assert!(
        notes.iter().any(|line| line.contains("catch-up job")),
        "Quorum fill: the writer must say what the fill waited for; its lines: {notes:?}"
    );

    // Release the lane: the parked replay lands, the fill ends, and the entry
    // the write queued behind it follows; the write acks on :28730 and :28734.
    env.cluster.set_fault(&set, G0.0, None);
    let next = tokio::time::timeout(Duration::from_secs(20), pending_write)
        .await
        .expect("Quorum fill: the write did not return once the lane was released")
        .expect("Quorum fill: the write task ended")
        .expect("Quorum fill: write ok");
    assert_eq!(next, lsn + 1, "Quorum fill: the head is not :28734's");
    drop(stopped);
    wait_port(G5.1);
    wait_for(
        "Quorum fill: all in_sync",
        Duration::from_secs(60),
        || async { graph_states(env).await == vec!["in_sync"; 3] },
    )
    .await;
}

/// Quorum read set (scale-audit H9R): the majority read of a pending open
/// must not stay frozen on the node states its `load_copies` saw once. The
/// rare `quorum_wait` hang: the monitor had marked :28734 `down` while
/// :28735 was still live when the open's resolve loaded the copies, so the
/// read set was [:28730, :28735] and :28734 — the node that came back — was
/// never read; the write's own resolve waited behind it on `quorum_lock`.
/// Here that snapshot is forced rather than raced: :28734 is `down` before
/// the open, and :28735 is up with its `_repl:state` reads held
/// (`Cluster::hold_state`; the monitor's probe does not read the row that
/// way, so the node stays `up` and counts as a live member). The resolve
/// then waits for :28735 for good; :28735 stops as in the race, and :28734
/// comes back. The first write must return within the bound. Before: the
/// gate never opened, and the note said `waiting for ["5"]` with :28734
/// answering.
async fn quorum_read_set(env: &Env) {
    const BOUND: Duration = Duration::from_secs(60);
    let set = commit_set_id(&env.ws);
    env.cluster
        .set_fault(&set, G0.0, Some(Fault::DropConnection));
    let lsn = write(env, "ahead-read-set").await;
    // Both holders of the entry stop before the old writer goes, and the
    // fault clears only after it (as `quorum_fill_wait`): nothing the old
    // writer left can catch :28730 up.
    let mut stopped = stop(&[G4.2, G5.2]);
    let old = env.layout.lock().await.take().expect("layout");
    drop(old);
    tokio::time::sleep(Duration::from_millis(500)).await;
    env.cluster.set_fault(&set, G0.0, None);
    assert!(
        position(env, G0).await.0 < lsn,
        "Read set: :28730 is not behind"
    );
    // :28735 is back and `up`, a live member; :28734 stays stopped until the
    // monitor has marked it `down`.
    let g5 = stopped.0.remove(1);
    let _ = docker(&["start", &g5]);
    wait_port(G5.1);
    wait_for("Read set: :28734 down", Duration::from_secs(15), || async {
        node_state(env, G4.0).await == "down"
    })
    .await;
    wait_for("Read set: :28735 up", Duration::from_secs(15), || async {
        node_state(env, G5.0).await == "up"
    })
    .await;
    // :28735 answers the monitor's probe, but no `_repl:state` read.
    env.cluster
        .hold_state(G5.0, &url_of(G5), true)
        .await
        .expect("Read set: hold :28735's state reads");
    env.cluster
        .expire_lease(&lease_name(&env.ws))
        .await
        .expect("expire lease");
    let owner = Arc::new(GraphOwner::with_rerun(env.rerun_tx.clone()));
    let layout = tokio::time::timeout(
        Duration::from_secs(15),
        open_writer_with(&env.cluster, &env.ws, "graph-writer-read-set", owner),
    )
    .await
    .expect("Read set: open_writer_with must return with quorum_pending (D11)")
    .expect("Read set: open")
    .expect("Read set: lease");
    *env.layout.lock().await = Some(Arc::new(layout));

    let job = format!(
        "job-quorum-read-set-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("after-quorum-read-set", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let pending_write = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = env.layout.lock().await.as_ref().unwrap().clone();
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !pending_write.is_finished(),
        "Read set: the first write chose a reference from one copy"
    );
    // The resolve loaded its copies with :28734 `down` and :28735 live, so
    // its read set is [:28730, :28735] for good on the base. :28735 stops as
    // in the race; :28734, the copy at the head, comes back.
    let stopped5 = stop(&[G5.2]);
    let g4 = stopped.0.remove(0);
    let _ = docker(&["start", &g4]);
    wait_port(G4.1);
    let at = Instant::now();
    let next = tokio::time::timeout(BOUND, pending_write)
        .await
        .expect("Read set: the pending write never returned with :28734 back")
        .expect("Read set: write task ended")
        .expect("Read set: write ok");
    eprintln!(
        "H9R: the first write returned lsn={next} {:?} after :28734 answered",
        at.elapsed()
    );
    assert_eq!(next, lsn + 1, "Read set: the head is not :28734's");
    drop(stopped5);
    wait_port(G5.1);
    env.cluster
        .hold_state(G5.0, &url_of(G5), false)
        .await
        .expect("Read set: release :28735's state reads");
    wait_for("Read set: all in_sync", Duration::from_secs(60), || async {
        graph_states(env).await == vec!["in_sync"; 3]
    })
    .await;
}

/// Refused with lost replies: :28734 rejects the body while :28730 and
/// :28735 apply it and lose the reply, so nobody confirms the entry. The
/// resends meet `already` on the two that hold it and the call returns `Ok`.
/// The copy that rejected is not left in the live stream: the repair's
/// resend is refused again and it is `failed`. `lost` is not called. Last,
/// because :28734 stays `failed`.
async fn refused_body_with_lost_replies(env: &Env) {
    let set = commit_set_id(&env.ws);
    let lost_before = env.owner.lock().await.lost_jobs().len();
    let head = position(env, G0).await.0;
    let lsn = head + 1;
    let job = format!(
        "job-refused-miss-{}",
        env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let docs = docs_for("refused-miss", &next_ids(env));
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    for node in [G0, G5] {
        env.cluster
            .set_fault(&set, node.0, Some(Fault::DropReplyOnce));
    }
    env.cluster
        .set_fault(&set, G4.0, Some(Fault::RejectBodyAlways));
    let layout = env.layout.lock().await;
    let got = tokio::time::timeout(
        Duration::from_secs(30),
        project(layout.as_ref().expect("writer"), &job, &docs),
    )
    .await
    .expect("Refused with lost replies: the call never returned")
    .expect("Refused with lost replies: the write failed");
    drop(layout);
    assert_eq!(
        got, lsn,
        "Refused with lost replies: the entry took another lsn"
    );
    for node in [G0, G5] {
        env.cluster.set_fault(&set, node.0, None);
        assert_eq!(
            tag_at(env, node, lsn).await,
            job,
            "Refused with lost replies: {} lacks the entry",
            node.1
        );
    }
    wait_for(
        "Refused with lost replies: :28734 left the live stream",
        Duration::from_secs(30),
        || async { graph_states(env).await == vec!["in_sync", "failed", "in_sync"] },
    )
    .await;
    env.cluster.set_fault(&set, G4.0, None);
    assert_eq!(
        env.owner.lock().await.lost_jobs().len(),
        lost_before,
        "Refused with lost replies: lost was called"
    );
}

/// Review C2, case 1 (D15): a wiki raised from one copy to three mid-join.
/// The two new rows are `joining`, with no database behind them, and a new
/// writer claims while `ack` is still 1 (audit D14). The claim waits for no
/// majority and the joining copies elect nothing: :28730 is the reference,
/// the next write continues its history, the joining copies are filled from
/// it by snapshot, nothing restarts at lsn 0, no epoch moves, and `ack`
/// follows to 2 once two copies are `in_sync`.
///
/// Not covered here (a follow-up to scale-audit H18): a claim that misses
/// :28730's state read while only empty `joining` copies answer. It returns
/// with :28730 unseen and the next write continues the history from it, as
/// D14 says; but the claim also concludes a restart from those empty answers
/// (every read copy empty), so the epoch moves and the shards are rebuilt
/// although nothing restarted.
async fn joining_copies_do_not_form_the_quorum(env: &Env) {
    let world = world();
    let ws = ws_homed_on_node_0(env, "gcj").await;
    let set = commit_set_id(&ws);
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let first = open_writer_with(
        &env.cluster,
        &ws,
        "graph-writer-join-1",
        Arc::new(GraphOwner::default()),
    )
    .await
    .expect("open")
    .expect("lease");
    let mut seeded = Vec::new();
    for n in 0..5 {
        seeded.push(write_on(env, &first, &format!("joining-{n}")).await);
    }
    assert_eq!(seeded, vec![1, 2, 3, 4, 5], "Joining: the seed writes");
    drop(first);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
    // Raised to three copies while no writer holds the set: `copies` go to 3
    // first and `ack` stays 1 (audit D14). The two new rows are `joining`,
    // and no database is behind them.
    set_graph_copies(&world.pg, &ws, 3)
        .await
        .expect("graph copies");
    assert_eq!(
        policy_of(env, &set).await,
        (3, 1, 1),
        "Joining: copies go to 3 first; ack stays 1 while one copy is in_sync"
    );
    for node in [G4, G5] {
        env.cluster
            .upsert_copy(&set, node.0, "joining")
            .await
            .expect("joining copy");
    }
    let epoch = layout_epoch(env, &ws).await;
    let kept = log_tags_of(env, &set, G0).await;
    // `ack` 1 (D14): the claim waits for no majority. It reads :28730 and the
    // joining copies, elects the reference from :28730 alone, and fills the
    // joining copies off the claim.
    let second = open_writer_with(
        &env.cluster,
        &ws,
        "graph-writer-join-2",
        Arc::new(GraphOwner::default()),
    )
    .await
    .expect("open")
    .expect("lease");
    // :28730 is the reference: the next write continues its history.
    let next = write_on(env, &second, "joining-after").await;
    assert_eq!(
        next, 6,
        "Joining: the joining copies elected the reference; the write took lsn {next}"
    );
    wait_for(
        "Joining: :28734 and :28735 filled from :28730",
        Duration::from_secs(60),
        || async {
            graph_states_of(env, &set).await == vec!["in_sync"; 3]
                && position_of(env, &set, G4).await.0 >= 6
                && position_of(env, &set, G5).await.0 >= 6
        },
    )
    .await;
    assert_eq!(
        layout_epoch(env, &ws).await,
        epoch,
        "Joining: the epoch moved"
    );
    let tags = log_tags_of(env, &set, G0).await;
    assert_eq!(tags[..5], kept[..], "Joining: :28730 lost its history");
    for node in [G4, G5] {
        assert_eq!(
            log_tags_of(env, &set, node).await[..5],
            kept[..],
            "Joining: {} was not filled from :28730",
            node.1
        );
    }
    // `ack` follows the copies once two are `in_sync`.
    wait_for(
        "Joining: ack 2 with the copies in_sync",
        Duration::from_secs(60),
        || async { policy_of(env, &set).await == (3, 2, 3) },
    )
    .await;
    drop(second);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
}

/// scale-audit L20, review C2's case 1 with :28730 slow: the claim of the
/// scenario above that misses :28730's state read while only the empty
/// `joining` copies answer. Raised to three copies with `ack` still 1 (D14),
/// two `joining` rows and no database behind them, :28730's `_repl:state`
/// reads held (`Cluster::hold_state`). The claim returns with :28730 unseen,
/// and the joining copies elect nothing: a write while :28730 is silent is
/// refused (`unseen copy`), no lsn is issued and nothing reaches the joining
/// copies; once it answers, the next write continues its history (lsn 6, not
/// 1), nothing of the acknowledged history is lost, and :28734 and :28735
/// are filled from :28730 (the probe's catch-up, which the held read does
/// not reach). Not asserted: the claim also reads the two empty answers as a
/// restart, so the epoch moves although nothing restarted (the
/// `joining_copies_do_not_form_the_quorum` note; found, not changed).
async fn takeover_misses_node_0_while_joining_copies_are_empty(env: &Env) {
    let world = world();
    let ws = ws_homed_on_node_0(env, "gcm").await;
    let set = commit_set_id(&ws);
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let first = open_writer_with(
        &env.cluster,
        &ws,
        "graph-writer-miss-1",
        Arc::new(GraphOwner::default()),
    )
    .await
    .expect("open")
    .expect("lease");
    let mut seeded = Vec::new();
    for n in 0..5 {
        seeded.push(write_on(env, &first, &format!("miss-{n}")).await);
    }
    assert_eq!(seeded, vec![1, 2, 3, 4, 5], "Miss: the seed writes");
    first.sweep_now().await.expect("Miss: sweep");
    drop(first);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
    set_graph_copies(&world.pg, &ws, 3)
        .await
        .expect("graph copies");
    assert_eq!(
        policy_of(env, &set).await,
        (3, 1, 1),
        "Miss: copies go to 3 first; ack stays 1 while one copy is in_sync"
    );
    for node in [G4, G5] {
        env.cluster
            .upsert_copy(&set, node.0, "joining")
            .await
            .expect("joining copy");
    }
    let kept = log_tags_of(env, &set, G0).await;
    assert_eq!(kept.len(), 5, "Miss: :28730 holds the five entries");
    // :28730 answers nothing while the claim reads: only the empty joining
    // copies answer, and with `ack` 1 the claim returns on them.
    env.cluster
        .hold_state(G0.0, &url_of(G0), true)
        .await
        .expect("Miss: hold :28730's state reads");
    let owner = Arc::new(GraphOwner::default());
    let second = Arc::new(
        tokio::time::timeout(
            Duration::from_secs(15),
            open_writer_with(&env.cluster, &ws, "graph-writer-miss-2", Arc::clone(&owner)),
        )
        .await
        .expect("Miss: the claim waited for :28730 on an `ack` 1 set")
        .expect("Miss: open")
        .expect("Miss: lease"),
    );
    let n = env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let docs = docs_for("miss-after", &[format!("gcpa{n}"), format!("gcpb{n}")]);
    let job = format!("job-miss-after-{n}");
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let tag = job.clone();
    let pending = {
        // The task holds an `Arc` of the writer, so the slot may change under it.
        let layout = Arc::clone(&second);
        tokio::spawn(async move { project(&layout, &job, &docs).await })
    };
    // No lsn is issued while :28730, the only copy with a history, is silent:
    // the write is refused as `unseen copy`, and nothing above the five
    // entries reaches the joining copies (the probe fills them from :28730,
    // which the claim's held read does not reach).
    let refused = tokio::time::timeout(Duration::from_secs(10), pending)
        .await
        .expect("Miss: the write hung with :28730 unseen")
        .expect("Miss: write task ended");
    let err = refused.expect_err("Miss: a write was issued with :28730 unseen");
    assert!(
        format!("{err:#}").contains("unseen copy"),
        "Miss: the write failed for another reason: {err:#}"
    );
    for node in [G4, G5] {
        assert!(
            position_of(env, &set, node).await.0 <= 5,
            "Miss: {} was written to while :28730 was silent",
            node.1
        );
        assert!(
            !log_tags_of(env, &set, node).await.contains(&tag),
            "Miss: {} holds the refused write",
            node.1
        );
    }
    env.cluster
        .hold_state(G0.0, &url_of(G0), false)
        .await
        .expect("Miss: release :28730's state reads");
    let next = write_on(env, &second, "miss-after-again").await;
    eprintln!("L20 miss: the write after the claim took lsn={next}");
    assert_eq!(
        next, 6,
        "Miss: the empty joining copies were elected the reference; the write took lsn {next}"
    );
    wait_for(
        "Miss: :28734 and :28735 filled from :28730",
        Duration::from_secs(60),
        || async {
            graph_states_of(env, &set).await == vec!["in_sync"; 3]
                && position_of(env, &set, G4).await.0 >= 6
                && position_of(env, &set, G5).await.0 >= 6
        },
    )
    .await;
    assert_eq!(
        log_tags_of(env, &set, G0).await[..5],
        kept[..],
        "Miss: :28730 lost its history"
    );
    for node in [G4, G5] {
        assert_eq!(
            log_tags_of(env, &set, node).await[..5],
            kept[..],
            "Miss: {} was not filled from :28730",
            node.1
        );
    }
    assert!(
        owner.lost_jobs().is_empty(),
        "Miss: lost was called: {:?}",
        owner.lost_jobs()
    );
    drop(second);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
}

/// A workspace of the test form whose graph commit set has node 0 as its
/// one-copy home: the production premise of the two raise scenarios, where a
/// one-copy graph wiki runs on :28730 alone until `set_graph_copies(3)` seeds
/// :28734 and :28735 and raises it. The homes are the placement's own
/// (`surrealastic::homes` over the graph pool as this file seeds it, nodes 0,
/// 4 and 5): for a set id whose one-copy home is :28734 or :28735 the open
/// itself places a second copy there, filled from :28730 before any raise, and
/// `ack` 2 is then right from the first pass after the raise (scale-audit
/// H18). The home is `xxh3("{set_id}:{node_id}")`, so one id in three or so
/// does not do: the first id, then `x1`, `x2`, ... until the home is node 0.
async fn ws_homed_on_node_0(env: &Env, prefix: &str) -> String {
    let members: Vec<Member> = sqlx::query_as::<_, (String, String, i32, String)>(
        "SELECT node_id, zone, weight, state FROM repl_node WHERE pool = 'graph'",
    )
    .fetch_all(&env.pool)
    .await
    .expect("graph nodes")
    .into_iter()
    .map(|(node_id, zone, weight, state)| Member {
        node_id,
        zone,
        weight,
        state: NodeState::parse(&state),
    })
    .collect();
    let pid = std::process::id();
    let one = vec!["0".to_string()];
    let ws = (0_u32..)
        .map(|n| {
            if n == 0 {
                format!("{prefix}{pid}")
            } else {
                format!("{prefix}{pid}x{n}")
            }
        })
        .find(|ws| homes(&commit_set_id(ws), 1, &members) == one)
        .expect("a workspace whose one graph copy is homed on node 0");
    eprintln!("H18 {prefix}: workspace {ws}, its one graph copy homed on node 0");
    ws
}

/// scale-audit H18 (D14): a wiki raised from one graph copy to three while a
/// writer holds it. `copies` go to 3 first and `ack` stays 1 until two copies
/// are `in_sync`: with both joining copies held in their snapshot, every
/// write returns at once on :28730 alone, `repl_set.ack` is 1 while one copy
/// is `in_sync`, and the read that first sees 2 sees two copies `in_sync`.
/// The new copies hold the history the snapshot carried.
async fn ack_follows_the_copies(env: &Env) {
    let world = world();
    let ws = ws_homed_on_node_0(env, "gca").await;
    let set = commit_set_id(&ws);
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let first = open_writer_with(
        &env.cluster,
        &ws,
        "graph-writer-ack-1",
        Arc::new(GraphOwner::default()),
    )
    .await
    .expect("open")
    .expect("lease");
    // One copy, on :28730, before the raise.
    assert_eq!(
        graph_states_of(env, &set).await,
        vec!["in_sync"],
        "Ack: the wiki runs on one copy before the raise"
    );
    let mut seeded = Vec::new();
    for n in 0..5 {
        seeded.push(write_on(env, &first, &format!("ack-{n}")).await);
    }
    assert_eq!(seeded, vec![1, 2, 3, 4, 5], "Ack: the seed writes");
    let kept = log_tags_of(env, &set, G0).await;
    // Every snapshot is held at `L0` from here on: the joining copies stay
    // `joining` until the writes below are done.
    env.cluster.hold_snapshots(true);
    set_graph_copies(&world.pg, &ws, 3)
        .await
        .expect("graph copies");
    assert_eq!(
        policy_of(env, &set).await,
        (3, 1, 1),
        "Ack: copies go to 3 first; ack stays 1 while one copy is in_sync"
    );
    wait_for(
        "Ack: both joining copies held in their snapshot",
        Duration::from_secs(60),
        || async { env.cluster.snapshots_waiting() >= 2 },
    )
    .await;
    assert_eq!(
        graph_states_of(env, &set).await,
        vec!["in_sync", "joining", "joining"],
        "Ack: the joining copies are held"
    );
    // Writes never wait for the join: each returns at once, on :28730 alone.
    let mut written = Vec::new();
    for n in 0..3 {
        let started = Instant::now();
        let lsn = tokio::time::timeout(
            Duration::from_secs(5),
            write_on(env, &first, &format!("ack-during-{n}")),
        )
        .await
        .expect("Ack: a write waited for the held join");
        eprintln!(
            "H18 ack_follows_the_copies: write during the join returned lsn={lsn} in {:?}",
            started.elapsed()
        );
        written.push(lsn);
    }
    assert_eq!(
        written,
        vec![6, 7, 8],
        "Ack: the writes continued the history"
    );
    assert_eq!(
        policy_of(env, &set).await,
        (3, 1, 1),
        "Ack: ack rose while one copy is in_sync"
    );
    assert_eq!(
        position_of(env, &set, G0).await.0,
        8,
        "Ack: :28730 did not ack the writes alone"
    );
    // The moment ack is 2, two copies are `in_sync`: one read sees both.
    env.cluster.hold_snapshots(false);
    let deadline = Instant::now() + Duration::from_secs(60);
    let in_sync = loop {
        let (_, ack, in_sync) = policy_of(env, &set).await;
        if ack == 2 {
            break in_sync;
        }
        assert_eq!(ack, 1, "Ack: ack {ack} with {in_sync} copies in_sync");
        assert!(
            Instant::now() < deadline,
            "Ack: ack never followed the copies"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        in_sync >= 2,
        "Ack: ack became 2 with {in_sync} copies in_sync"
    );
    wait_for(
        "Ack: three copies in_sync at the head",
        Duration::from_secs(60),
        || async {
            graph_states_of(env, &set).await == vec!["in_sync"; 3]
                && position_of(env, &set, G4).await.0 >= 8
                && position_of(env, &set, G5).await.0 >= 8
        },
    )
    .await;
    assert_eq!(
        policy_of(env, &set).await,
        (3, 2, 3),
        "Ack: the policy after the join"
    );
    for node in [G4, G5] {
        assert_eq!(
            log_tags_of(env, &set, node).await[..5],
            kept[..],
            "Ack: {} was not filled from :28730 by snapshot",
            node.1
        );
    }
    drop(first);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
}

/// Review C2, case 2 (D15, D8): three graph copies, two wiped, the third
/// paused at the claim. Two empty copies are not a quorum: after `down` the
/// claim opens with every copy unseen, and the set runs on the empty majority.
/// When the survivor answers with its history it is `failed`/`survivor`: its
/// log stays, `lost` is not called, and the writer says how to export it.
async fn a_silent_survivor_is_quarantined(env: &Env) {
    let world = world();
    let ws = format!("gcs{}", std::process::id());
    let set = commit_set_id(&ws);
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let first = open_writer_with(
        &env.cluster,
        &ws,
        "graph-writer-survivor-1",
        Arc::new(GraphOwner::default()),
    )
    .await
    .expect("open")
    .expect("lease");
    set_graph_copies(&world.pg, &ws, 3)
        .await
        .expect("graph copies");
    wait_for(
        "Survivor: three copies in_sync",
        Duration::from_secs(60),
        || async { graph_states_of(env, &set).await == vec!["in_sync"; 3] },
    )
    .await;
    let mut written = Vec::new();
    for n in 0..5 {
        written.push(write_on(env, &first, &format!("survivor-{n}")).await);
    }
    assert_eq!(written, vec![1, 2, 3, 4, 5], "Survivor: the five jobs");
    // Postgres' positions are what the next claim knows of the copies.
    first.sweep_now().await.expect("Survivor: sweep");
    let kept = log_tags_of(env, &set, G5).await;
    assert_eq!(kept.len(), 5, "Survivor: :28735 holds the five entries");
    drop(first);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
    wipe_of(env, &set, G0).await;
    wipe_of(env, &set, G4).await;
    let owner = Arc::new(GraphOwner::default());
    let paused = pause(&[G5.2]);
    let captured = capture_stderr();
    let layout = open_writer_with(
        &env.cluster,
        &ws,
        "graph-writer-survivor-2",
        Arc::clone(&owner),
    )
    .await
    .expect("open")
    .expect("lease");
    // A copy unseen since the claim is left out after `down`: the empty
    // majority runs the set from lsn 1 without :28735.
    tokio::time::sleep(Duration::from_millis(3600)).await;
    let restarted = write_on(env, &layout, "survivor-on-the-majority").await;
    drop(paused);
    wait_port(G5.1);
    wait_for(
        "Survivor: :28735 answered",
        Duration::from_secs(90),
        || async {
            matches!(
                copy_row_of(env, &set, G5.0).await.0.as_str(),
                "failed" | "in_sync"
            ) && !layout.is_catching(&set, G5.0).await
        },
    )
    .await;
    let after = write_on(env, &layout, "survivor-after").await;
    let stderr = release_stderr(captured);
    let (state, reason) = copy_row_of(env, &set, G5.0).await;
    let tags = log_tags_of(env, &set, G5).await;
    let lost = owner.lost_jobs().len();
    let notes: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains(&set))
        .collect();
    let notes: String = notes
        .iter()
        .rev()
        .take(25)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        state == "failed" && reason.as_deref() == Some("survivor") && tags == kept && lost == 0,
        "Survivor: :28735 is {state}/{reason:?}, holds {} log rows (kept {}), lost {lost} jobs; the majority wrote {restarted} then {after}\n{notes}",
        tags.len(),
        kept.len()
    );
    assert!(
        stderr.contains(&format!("surrealastic: {set} {} (", G5.0))
            && stderr.contains("survivor of the restarted history")
            && stderr.contains(&format!("{}/export -o {ws}-{}.surql", url_of(G5), G5.0)),
        "Survivor: the writer did not log the export hint: {stderr}"
    );
    for node in [G0, G4] {
        assert!(
            position_of(env, &set, node).await.0 >= after,
            "Survivor: {} did not run on without :28735",
            node.1
        );
    }
    drop(layout);
    env.cluster
        .expire_lease(&lease_name(&ws))
        .await
        .expect("expire lease");
}

// ---------------------------------------------------------------------------

fn next_ids(env: &Env) -> Vec<String> {
    let n = env.jobs.load(std::sync::atomic::Ordering::Relaxed);
    vec![format!("gcpa{n}"), format!("gcpb{n}")]
}

fn docs_for(tag: &str, ids: &[String]) -> Vec<Doc> {
    ids.iter().map(|id| doc(id, &format!("{SHARED} {tag}"))).collect()
}

/// One job through the current writer. Returns its graph lsn.
async fn write(env: &Env, tag: &str) -> i64 {
    let n = env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ids = vec![format!("gcpa{n}"), format!("gcpb{n}")];
    let docs = docs_for(tag, &ids);
    let job = format!("job-{tag}-{n}");
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    let layout = env.layout.lock().await;
    project(layout.as_ref().expect("writer"), &job, &docs)
        .await
        .unwrap_or_else(|err| panic!("write {tag}: {err:#}"))
}

/// `(applied_lsn, applied_fence)` on one graph copy, or `(0, 0)`.
async fn position(env: &Env, node: (&str, u16, &str)) -> (i64, i64) {
    let database = copy_database(env, node.0).await;
    let out = sql_quiet(
        node.1,
        &format!("USE NS graph DB `{database}`; SELECT applied_lsn, applied_fence FROM _repl:state;"),
    );
    let Some(out) = out else { return (0, 0) };
    let value: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    let row = value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .cloned()
        .unwrap_or_default();
    (
        row.get("applied_lsn").and_then(serde_json::Value::as_i64).unwrap_or(0),
        row.get("applied_fence").and_then(serde_json::Value::as_i64).unwrap_or(0),
    )
}

async fn tag_at(env: &Env, node: (&str, u16, &str), lsn: i64) -> String {
    let database = copy_database(env, node.0).await;
    let out = sql_quiet(node.1, &format!("USE NS graph DB `{database}`; SELECT VALUE tag FROM ONLY _repl_log:{lsn};"))
        .unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `tag` and `body` of one log row, as the copy stored it.
async fn log_body(env: &Env, node: (&str, u16, &str), lsn: i64) -> String {
    let database = copy_database(env, node.0).await;
    let out = sql_quiet(
        node.1,
        &format!("USE NS graph DB `{database}`; SELECT tag, body FROM ONLY _repl_log:{lsn};"),
    )
    .unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .map(|row| row.to_string())
        .unwrap_or_default()
}

async fn log_tags(env: &Env, node: (&str, u16, &str)) -> Vec<String> {
    log_tags_of(env, &commit_set_id(&env.ws), node).await
}

/// Tags of a graph copy's `_repl_log`, of any wiki's commit set.
async fn log_tags_of(env: &Env, set: &str, node: (&str, u16, &str)) -> Vec<String> {
    let database = copy_database_of(env, set, node.0).await;
    let out = sql_quiet(node.1, &format!("USE NS graph DB `{database}`; SELECT VALUE tag FROM _repl_log;"))
        .unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(|rows| rows.as_array())
        .map(|rows| rows.iter().filter_map(|tag| tag.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// What `project` wrote for one document, read on one graph copy: the
/// `page`, `heading` and `mention` counts of the wiki and those of its
/// `contains` and `mentions` relation tables, and whether the page contains
/// its `h1` and that heading mentions its mention.
struct GraphRows {
    pages: i64,
    headings: i64,
    mentions: i64,
    contains_edges: i64,
    mentions_edges: i64,
    contains: bool,
    mentioned: bool,
}

async fn page_count(env: &Env, node: (&str, u16, &str)) -> i64 {
    let database = copy_database(env, node.0).await;
    sql_count(
        node.1,
        &format!("USE NS graph DB `{database}`; SELECT VALUE count() FROM page GROUP ALL;"),
    )
}

async fn graph_rows_of(env: &Env, node: (&str, u16, &str), doc: &str) -> GraphRows {
    let database = copy_database(env, node.0).await;
    let use_db = format!("USE NS graph DB `{database}`;");
    let count = |table: &str| {
        sql_count(
            node.1,
            &format!("{use_db} SELECT VALUE count() FROM {table} GROUP ALL;"),
        )
    };
    let contains = sql_quiet(
        node.1,
        &format!("{use_db} SELECT VALUE ->contains->heading FROM page:{doc};"),
    )
    .unwrap_or_default();
    let mentioned = sql_quiet(
        node.1,
        &format!("{use_db} SELECT VALUE ->mentions->mention FROM heading:['{doc}', 'h1'];"),
    )
    .unwrap_or_default();
    GraphRows {
        pages: count("page"),
        headings: count("heading"),
        mentions: count("mention"),
        contains_edges: count("contains"),
        mentions_edges: count("mentions"),
        contains: contains.contains(&format!("heading:['{doc}', 'h1']")),
        mentioned: mentioned.contains(&format!("mention:['{doc}', 'h1', 'uuid', 0]")),
    }
}

/// The one count a `/sql` statement answers (`SELECT ... count() ...
/// GROUP ALL` gives `[{"count": n}]`), or -1 when it did not answer one.
fn sql_count(port: u16, body: &str) -> i64 {
    let out = sql_quiet(port, body).unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    let last = value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first());
    match last {
        Some(serde_json::Value::Object(row)) => {
            row.get("count").and_then(serde_json::Value::as_i64)
        }
        Some(serde_json::Value::Number(n)) => n.as_i64(),
        _ => None,
    }
    .unwrap_or(-1)
}

/// Remove a graph copy's database, as a wiped volume would.
async fn wipe(env: &Env, node: (&str, u16, &str)) {
    wipe_of(env, &commit_set_id(&env.ws), node).await;
}

async fn wipe_of(env: &Env, set: &str, node: (&str, u16, &str)) {
    let database = copy_database_of(env, set, node.0).await;
    sql(node.1, &format!("USE NS graph; REMOVE DATABASE IF EXISTS `{database}`;"));
}

async fn copy_database(env: &Env, node: &str) -> String {
    copy_database_of(env, &commit_set_id(&env.ws), node).await
}

async fn copy_database_of(env: &Env, set: &str, node: &str) -> String {
    let database: Option<String> =
        sqlx::query_scalar("SELECT database FROM repl_copy WHERE set_id = $1 AND node_id = $2")
            .bind(set)
            .bind(node)
            .fetch_optional(&env.pool)
            .await
            .expect("copy database")
            .flatten();
    // NULL means the copy still serves the set's own database: the wiki's name.
    database.unwrap_or_else(|| graph_database(set.trim_start_matches("graph:")))
}

/// Graph copy states, in node order (0, 4, 5).
async fn graph_states(env: &Env) -> Vec<String> {
    graph_states_of(env, &commit_set_id(&env.ws)).await
}

/// `repl_set.(copies, ack)` of the test wiki's graph set.
async fn policy(env: &Env) -> (i32, i32) {
    let (copies, ack, _) = policy_of(env, &commit_set_id(&env.ws)).await;
    (copies, ack)
}

/// `(copies, ack, copies in_sync)` of a graph set, in one read, so `ack` is
/// never compared with an `in_sync` count read at another moment.
async fn policy_of(env: &Env, set: &str) -> (i32, i32, i64) {
    sqlx::query_as(
        "SELECT s.copies, s.ack,
                (SELECT count(*) FROM repl_copy c
                  WHERE c.set_id = s.set_id AND c.state = 'in_sync')
           FROM repl_set s WHERE s.set_id = $1",
    )
    .bind(set)
    .fetch_one(&env.pool)
    .await
    .expect("graph set policy")
}

async fn graph_states_of(env: &Env, set: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM repl_copy WHERE set_id = $1 ORDER BY node_id")
        .bind(set)
        .fetch_all(&env.pool)
        .await
        .expect("graph states")
}

/// The monitor's state for one graph node (`repl_node.state`).
async fn node_state(env: &Env, node: &str) -> String {
    sqlx::query_scalar("SELECT state FROM repl_node WHERE node_id = $1")
        .bind(node)
        .fetch_one(&env.pool)
        .await
        .expect("node state")
}

/// `(state, reason)` of one graph copy's `repl_copy` row.
async fn copy_row_of(env: &Env, set: &str, node: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT state, reason FROM repl_copy WHERE set_id = $1 AND node_id = $2")
        .bind(set)
        .bind(node)
        .fetch_one(&env.pool)
        .await
        .expect("copy row")
}

/// `(applied_lsn, applied_fence)` on one graph copy of any wiki, or `(0, 0)`.
async fn position_of(env: &Env, set: &str, node: (&str, u16, &str)) -> (i64, i64) {
    let database = copy_database_of(env, set, node.0).await;
    let out = sql_quiet(
        node.1,
        &format!(
            "USE NS graph DB `{database}`; SELECT applied_lsn, applied_fence FROM _repl:state;"
        ),
    );
    let Some(out) = out else { return (0, 0) };
    let value: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    let row = value
        .as_array()
        .and_then(|results| results.last())
        .and_then(|last| last.get("result"))
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .cloned()
        .unwrap_or_default();
    (
        row.get("applied_lsn")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        row.get("applied_fence")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
    )
}

/// The epoch a wiki's layout is on: a restarted commit set moves it (H7).
async fn layout_epoch(env: &Env, ws: &str) -> i32 {
    sqlx::query_scalar("SELECT epoch FROM layout_db WHERE db_id = $1")
        .bind(db_id(ws))
        .fetch_one(&env.pool)
        .await
        .expect("layout epoch")
}

/// One job through a given wiki's writer. Returns its graph lsn.
async fn write_on(env: &Env, layout: &Layout, tag: &str) -> i64 {
    let n = env.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let docs = docs_for(tag, &next_ids(env));
    let job = format!("job-{tag}-{n}");
    env.bodies.lock().unwrap().insert(job.clone(), docs.clone());
    project(layout, &job, &docs)
        .await
        .unwrap_or_else(|err| panic!("write {tag}: {err:#}"))
}

fn url_of(node: (&str, u16, &str)) -> String {
    format!("http://127.0.0.1:{}", node.1)
}

/// The test process's stderr, redirected to a file from here until
/// `release_stderr`: the writer's log lines included.
fn capture_stderr() -> (PathBuf, i32) {
    use std::os::unix::io::AsRawFd;
    unsafe extern "C" {
        fn dup(fd: i32) -> i32;
        fn dup2(fd: i32, to: i32) -> i32;
    }
    let path = std::env::temp_dir().join(format!("graph-copies-stderr-{}", std::process::id()));
    let file = std::fs::File::create(&path).expect("stderr file");
    let saved = unsafe { dup(2) };
    assert!(saved >= 0, "dup stderr");
    unsafe { dup2(file.as_raw_fd(), 2) };
    (path, saved)
}

fn release_stderr(captured: (PathBuf, i32)) -> String {
    unsafe extern "C" {
        fn dup2(fd: i32, to: i32) -> i32;
        fn close(fd: i32) -> i32;
    }
    unsafe {
        dup2(captured.1, 2);
        close(captured.1);
    }
    std::fs::read_to_string(&captured.0).unwrap_or_default()
}

fn leading_number(text: &str) -> i64 {
    text.split(|c: char| !c.is_ascii_digit())
        .find(|part| !part.is_empty())
        .and_then(|part| part.parse().ok())
        .unwrap_or(0)
}

fn sql_quiet(port: u16, body: &str) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}/sql");
    let out = Command::new("curl")
        .args([
            "-sS", "--max-time", "5", "-u", "venus:venus", "-H", "Accept: application/json",
            "-H", "Content-Type: text/plain", "--data-binary", body, &url,
        ])
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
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

/// `wait_for` that gives up instead of panicking: `Err(how long it waited)`.
async fn wait_for_result<F, Fut>(within: Duration, mut check: F) -> Result<(), Duration>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    loop {
        if check().await {
            return Ok(());
        }
        if started.elapsed() >= within {
            return Err(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `env`'s own graph set reaches `want` (`Cluster::health`: its `in_sync`
/// copies on `up` nodes). Not the pool's: another test's workspace keeps a
/// `failed` copy on purpose, and this file's scenarios read one workspace.
async fn wait_health(env: &Env, want: Health, within: Duration) {
    let set = commit_set_id(&env.ws);
    let deadline = Instant::now() + within;
    loop {
        let health = env.cluster.health(&set).await.expect("health");
        if health == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Health of {set}: {health:?}, want {want:?}"
        );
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
            "venus-surreal-graph-1",
            "venus-surreal-graph-2",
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
            "surreal-graph-1",
            "surreal-graph-2",
        ]);
        for port in [28730_u16, 28731, 28732, 28734, 28735] {
            wait_port(port);
        }
        let name = format!("venus-gcopies-pg-{}", std::process::id());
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

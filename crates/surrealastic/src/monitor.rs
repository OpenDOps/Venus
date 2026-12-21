//! Failure detection (scale.md — failure detection). One monitor per cluster,
//! under lease `monitor`. It probes every node and writes `repl_node.state`.
//! It never writes data or copy state: writers react to `NOTIFY repl_map`.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::task::JoinHandle;

use crate::cluster::Cluster;
use crate::config::Config;
use crate::store;

/// Lease name of the monitor.
pub const MONITOR_LEASE: &str = "monitor";

/// Missed probes in a row before an `up` node is `suspect`.
pub const SUSPECT_AFTER: u32 = 3;

/// Bound on dialing and signing in to a node for the probe read. Separate from
/// the read itself: a node far away or behind TLS takes longer to dial than to
/// answer one row, and a probe that can never dial in time would keep a
/// healthy node from returning to `up` (step 11 review, issue 1).
const PROBE_CONNECT: Duration = Duration::from_secs(2);

/// Bound on the one-row `_repl:state` read on an open connection.
const PROBE_READ: Duration = crate::layout::PROBE_DIAL;

/// The monitor's own socket per node. Not the writer's maintenance sockets:
/// those run one statement at a time, and a long refill read on a healthy
/// node would otherwise make its probes miss (step 11 review, issue 1).
type Conns = tokio::sync::Mutex<HashMap<String, Arc<crate::link::Conn>>>;

/// What the monitor knows about one node between ticks.
#[derive(Debug, Clone)]
struct Seen {
    missed: u32,
    /// Last good probe, or when this holder took the lease: a node that was
    /// already gone is `down` one `REPL_DOWN_MS` after the takeover.
    good_at: Instant,
}

/// Next state for a node, or `None` to leave it. `draining` and `removed`
/// belong to the operator and placement.
pub(crate) fn next_state(
    state: &str,
    good: bool,
    missed: u32,
    since_good: std::time::Duration,
    down: std::time::Duration,
) -> Option<&'static str> {
    match state {
        "draining" | "removed" => None,
        _ if good => (state != "up").then_some("up"),
        "up" if missed >= SUSPECT_AFTER => Some("suspect"),
        "suspect" if since_good >= down => Some("down"),
        _ => None,
    }
}

/// scale-audit L1: every node row that is not `removed` must pass
/// [`Config::check_node_url`]; the first one refused is the error. `serve`
/// stops on it, so a deployment with the default password, or a plaintext
/// url, off loopback does not start.
pub(crate) fn check_nodes(
    nodes: &[(String, String, String)],
    config: &Config,
) -> anyhow::Result<()> {
    for (node, url, state) in nodes {
        if state == "removed" {
            continue;
        }
        config
            .check_node_url(url)
            .with_context(|| format!("refusing to start: node {node}"))?;
    }
    Ok(())
}

struct Shared {
    held: AtomicBool,
    fence: AtomicI64,
    probes: AtomicU64,
    stop: AtomicBool,
}

/// A running monitor. It keeps trying the lease while another process holds
/// it, and probes only while it holds it. Dropping it stops the task and keeps
/// the lease until it expires, like a process that died.
pub struct Monitor {
    shared: Arc<Shared>,
    task: Option<JoinHandle<()>>,
    cluster: Cluster,
    holder: String,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Monitor {
    pub async fn start(cluster: Cluster, holder: &str) -> anyhow::Result<Self> {
        store::ensure_lease(cluster.pool(), MONITOR_LEASE).await?;
        // Refuse to start on a node this process may not talk to (scale-audit
        // L1): the node rows are read once here, before any task dials.
        check_nodes(&store::load_nodes(cluster.pool()).await?, cluster.config())?;
        let shared = Arc::new(Shared {
            held: AtomicBool::new(false),
            fence: AtomicI64::new(0),
            probes: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let task = tokio::spawn(run(
            cluster.clone(),
            holder.to_string(),
            Arc::clone(&shared),
        ));
        Ok(Self {
            shared,
            task: Some(task),
            cluster,
            holder: holder.to_string(),
        })
    }

    /// This monitor holds lease `monitor` now.
    pub fn holds(&self) -> bool {
        self.shared.held.load(Ordering::Relaxed)
    }

    /// Probe rounds run while holding the lease.
    pub fn probes(&self) -> u64 {
        self.shared.probes.load(Ordering::Relaxed)
    }

    /// Stop and give the lease up at once, so another process takes it on its
    /// next try instead of after the lease runs out.
    pub async fn shutdown(mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if self.shared.held.load(Ordering::Relaxed) {
            let fence = self.shared.fence.load(Ordering::Relaxed);
            let _ =
                store::release_lease(self.cluster.pool(), MONITOR_LEASE, &self.holder, fence).await;
        }
    }
}

async fn run(cluster: Cluster, holder: String, shared: Arc<Shared>) {
    let config = cluster.config().clone();
    let mut seen: HashMap<String, Seen> = HashMap::new();
    let conns: Arc<Conns> = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let mut renewed: Option<Instant> = None;
    while !shared.stop.load(Ordering::Relaxed) {
        // Claim, or renew every `renew`. A failed renew gives the lease up:
        // two monitors never run at once.
        let due = renewed.map_or(true, |at| at.elapsed() >= config.renew);
        if due {
            match store::claim_lease(
                cluster.pool(),
                MONITOR_LEASE,
                &holder,
                config.lease.as_secs_f64(),
            )
            .await
            {
                Ok(Some((fence, _))) => {
                    if !shared.held.swap(true, Ordering::Relaxed)
                        || shared.fence.load(Ordering::Relaxed) != fence
                    {
                        // A fresh hold: every node starts with a good probe now.
                        seen.clear();
                    }
                    shared.fence.store(fence, Ordering::Relaxed);
                    renewed = Some(Instant::now());
                }
                Ok(None) | Err(_) => {
                    shared.held.store(false, Ordering::Relaxed);
                    renewed = None;
                }
            }
        }
        if shared.held.load(Ordering::Relaxed) {
            let fence = shared.fence.load(Ordering::Relaxed);
            if let Err(err) = tick(&cluster, &holder, fence, &mut seen, &conns).await {
                eprintln!("surrealastic: monitor: {err:#}");
            }
            shared.probes.fetch_add(1, Ordering::Relaxed);
        }
        tokio::time::sleep(config.probe).await;
    }
}

/// One probe round: every node at once, then the state changes.
async fn tick(
    cluster: &Cluster,
    holder: &str,
    fence: i64,
    seen: &mut HashMap<String, Seen>,
    conns: &Arc<Conns>,
) -> anyhow::Result<()> {
    // A drained node holds nothing: it is `removed`, and its row stays so the
    // id is never reused (step 12). Only while this monitor holds the lease.
    for node in store::drained_nodes(cluster.pool()).await? {
        if store::set_node_state(
            cluster.pool(),
            &node,
            "draining",
            "removed",
            MONITOR_LEASE,
            holder,
            fence,
        )
        .await?
        {
            eprintln!("surrealastic: monitor: node {node} draining -> removed");
        }
    }
    let nodes = store::load_nodes(cluster.pool()).await?;
    let mut probes = tokio::task::JoinSet::new();
    for (node, url, state) in nodes {
        if state == "removed" {
            continue;
        }
        let cluster = cluster.clone();
        let conns = Arc::clone(conns);
        probes.spawn(async move {
            let good = probe_node(&cluster, &conns, &node, &url).await;
            (node, state, good)
        });
    }
    let down = cluster.config().down;
    while let Some(joined) = probes.join_next().await {
        let Ok((node, state, good)) = joined else {
            continue;
        };
        let entry = seen.entry(node.clone()).or_insert_with(|| Seen {
            missed: 0,
            good_at: Instant::now(),
        });
        if good {
            entry.missed = 0;
            entry.good_at = Instant::now();
        } else {
            entry.missed = entry.missed.saturating_add(1);
        }
        let Some(to) = next_state(&state, good, entry.missed, entry.good_at.elapsed(), down) else {
            continue;
        };
        if store::set_node_state(
            cluster.pool(),
            &node,
            &state,
            to,
            MONITOR_LEASE,
            holder,
            fence,
        )
        .await?
        {
            eprintln!("surrealastic: monitor: node {node} {state} -> {to}");
        }
    }
    Ok(())
}

/// `GET /health`, then a one-row read of `_repl:state` in one database on that
/// node. A missing row or database still answers; a timeout does not. The
/// probe socket signs in as the namespace's reader (scale-audit M18): a sign-in
/// the node refused still proves it is alive, which matters for a node whose
/// first copy of that namespace is not ensured yet.
async fn probe_node(cluster: &Cluster, conns: &Conns, node: &str, url: &str) -> bool {
    if !crate::layout::node_ready(url, &cluster.config().tls_ca).await {
        conns.lock().await.remove(node);
        return false;
    }
    let Ok(target) = store::node_database(cluster.pool(), node).await else {
        return true;
    };
    let Some((namespace, database)) = target else {
        return true;
    };
    let dials = AtomicU64::new(0);
    let conn = match tokio::time::timeout(
        PROBE_CONNECT,
        crate::link::cached_reader(
            conns,
            node,
            &namespace,
            url,
            cluster.config(),
            &dials,
            cluster.dial_gate(),
        ),
    )
    .await
    {
        Ok(Ok(conn)) => conn,
        Ok(Err(err)) if crate::link::signin_refused(&err) => {
            conns.lock().await.remove(node);
            return true;
        }
        _ => return false,
    };
    let read = tokio::time::timeout(
        PROBE_READ,
        crate::link::query_json(
            &conn,
            &namespace,
            &database,
            "SELECT VALUE applied_lsn FROM _repl:state;",
        ),
    )
    .await;
    let good = match read {
        Ok(Ok(_)) => true,
        Ok(Err(err)) => format!("{err:#}").contains("does not exist"),
        Err(_) => false,
    };
    if !good {
        // The next probe dials again, with its own connect bound.
        conns.lock().await.remove(node);
    }
    good
}

#[cfg(test)]
mod tests {
    use super::{check_nodes, next_state};
    use std::time::Duration;

    const DOWN: Duration = Duration::from_secs(10);

    #[test]
    fn states() {
        let s = Duration::from_secs;
        assert_eq!(next_state("up", true, 0, s(0), DOWN), None);
        assert_eq!(next_state("up", false, 2, s(2), DOWN), None);
        assert_eq!(next_state("up", false, 3, s(3), DOWN), Some("suspect"));
        assert_eq!(next_state("suspect", false, 5, s(5), DOWN), None);
        assert_eq!(next_state("suspect", false, 10, s(10), DOWN), Some("down"));
        assert_eq!(next_state("suspect", true, 0, s(0), DOWN), Some("up"));
        assert_eq!(next_state("down", true, 0, s(0), DOWN), Some("up"));
        assert_eq!(next_state("down", false, 30, s(30), DOWN), None);
        // An up node is not moved straight to down: suspect comes first.
        assert_eq!(next_state("up", false, 20, s(20), DOWN), Some("suspect"));
        assert_eq!(next_state("draining", false, 20, s(20), DOWN), None);
        assert_eq!(next_state("draining", true, 0, s(0), DOWN), None);
    }

    /// scale-audit L1: a node row off loopback on a plaintext url, or on the
    /// default password, stops the start and names the node; loopback rows
    /// and `removed` ones do not.
    #[test]
    fn check_nodes_refuses_a_node_this_process_may_not_talk_to() {
        let config = crate::config::Config::from_lookup(|_| None);
        let row = |node: &str, url: &str, state: &str| {
            (node.to_string(), url.to_string(), state.to_string())
        };
        check_nodes(&[row("1", "http://127.0.0.1:28731", "up")], &config).expect("loopback");
        check_nodes(&[row("7", "ws://10.0.0.5:8000", "removed")], &config)
            .expect("a removed node is never dialed");
        let err = check_nodes(
            &[
                row("1", "http://127.0.0.1:28731", "up"),
                row("3", "ws://10.0.0.5:8000", "down"),
            ],
            &config,
        )
        .expect_err("a node off loopback");
        let text = format!("{err:#}");
        assert!(
            text.contains("refusing to start: node 3") && text.contains("off loopback"),
            "{text}"
        );
    }
}

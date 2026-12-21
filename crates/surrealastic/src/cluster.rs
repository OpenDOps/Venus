//! Process-local connections and the map. Postgres is not on the per-entry path.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Context;
use sqlx::PgPool;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::link::Conn;
use crate::place::Health;
use crate::store::{self, CopyRow, SetRow};
use crate::writer::Writer;

#[derive(Clone)]
pub struct Cluster {
    inner: Arc<Inner>,
}

struct Inner {
    pool: PgPool,
    config: Config,
    /// The one `LISTEN repl_map` of this cluster, started by the first
    /// subscriber. Every layout and the router share it (monitor review M2).
    map_watch: std::sync::OnceLock<MapWatch>,
    /// Test hooks: `LISTEN repl_map` connections opened, and `repl_node`
    /// reads the listener ran.
    #[cfg(feature = "fault")]
    map_listens: std::sync::atomic::AtomicU64,
    #[cfg(feature = "fault")]
    node_loads: std::sync::atomic::AtomicU64,
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    /// Per-node maintenance pool (`MAINT_POOL_SIZE` sockets) for catch-up
    /// reads, refill writes, `_layout_commit`/`_layout_item` pages, retention,
    /// and row verify. Live entries stay alone on `conns` (H10).
    maint_conns: Mutex<HashMap<String, Arc<MaintPool>>>,
    /// Per-node-and-namespace pool of read-only sockets (`MAINT_POOL_SIZE`
    /// each), signed in as the namespace's reader: the router reads here and
    /// nothing else does (scale-audit M18). Keyed `node \u{1f} namespace`.
    read_conns: Mutex<HashMap<String, Arc<MaintPool>>>,
    maint_dials: std::sync::atomic::AtomicU64,
    /// Test hook: maintenance queries to these nodes wait this long first.
    #[cfg(feature = "fault")]
    slow_maintenance: std::sync::Mutex<HashMap<String, std::time::Duration>>,
    /// Test hook: canned `INFO FOR DB;` answers returned by `maint_json`.
    #[cfg(feature = "fault")]
    fake_info_db: std::sync::Mutex<HashMap<String, serde_json::Value>>,
    /// Test hook: SQL scripts sent to each node through `maint_raw`.
    #[cfg(feature = "fault")]
    maint_sql_log: std::sync::Mutex<HashMap<String, Vec<String>>>,
    /// WebSocket connections opened by this process, all nodes together.
    dials: std::sync::atomic::AtomicU64,
    /// Per node: one dial in flight at a time per socket class, and the last
    /// failed dial kept for a probe interval. Every socket of the process
    /// goes through it (scale-audit L8).
    dial_gate: crate::link::DialGate,
    /// Snapshots into each node, at most `REPL_MAX_BUILDS_PER_NODE` at once,
    /// across every set this process writes.
    builds: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
    builds_running: std::sync::Mutex<HashMap<String, u32>>,
    builds_peak: std::sync::Mutex<HashMap<String, u32>>,
    snapshots: std::sync::atomic::AtomicU64,
    /// Shard copies emptied and refilled from the commit set.
    refills: std::sync::atomic::AtomicU64,
    /// Range deletes of `_repl_log` (one per copy per retain).
    trims: std::sync::atomic::AtomicU64,
    /// Test hook: a snapshot waits when it reaches this stage. `0` runs through.
    snapshot_stop: std::sync::atomic::AtomicU8,
    /// The stage a snapshot is waiting at, or `0`.
    snapshot_stage: std::sync::atomic::AtomicU8,
    snapshots_waiting: std::sync::atomic::AtomicU64,
    /// Bytes in the dump the current snapshot has exported. `0` before that.
    snapshot_dump: std::sync::atomic::AtomicU64,
    /// Test hooks: a fault on one copy's sends, and sends per copy.
    #[cfg(feature = "fault")]
    faults: std::sync::Mutex<HashMap<String, Fault>>,
    #[cfg(feature = "fault")]
    copy_sends: std::sync::Mutex<HashMap<String, u64>>,
    /// Sends that have entered `Fault::HoldSend` and are waiting to be released.
    #[cfg(feature = "fault")]
    hold_entered: std::sync::Mutex<HashMap<String, u64>>,
    /// Test hook: a version string substituted for one copy. The real server
    /// version is read when a copy has no substitute (divergence.md step 5).
    #[cfg(feature = "fault")]
    versions: std::sync::Mutex<HashMap<String, String>>,
    /// Nodes whose `_repl:state` reads fail. Kept per node, not per socket, so
    /// a redial (the claim's `refused_host`) gets the same fault.
    #[cfg(feature = "fault")]
    held_states: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Test hooks: a claim waits between its first fill pass and the recheck
    /// while `recheck_held` is set, and raises `recheck_waiting` while it does.
    #[cfg(feature = "fault")]
    recheck_held: std::sync::atomic::AtomicBool,
    #[cfg(feature = "fault")]
    recheck_waiting: std::sync::atomic::AtomicBool,
    /// Test hooks: a refill waits after it built its copies and before the
    /// switch while `switch_held` is set, and raises `switch_waiting` while it
    /// does. On the cluster, so a refill a claim queues can be held too.
    #[cfg(feature = "fault")]
    switch_held: std::sync::atomic::AtomicBool,
    #[cfg(feature = "fault")]
    switch_waiting: std::sync::atomic::AtomicBool,
    /// Test hook: this many lease renews fail with an injected error.
    #[cfg(feature = "fault")]
    renew_failures: std::sync::atomic::AtomicU32,
    /// One lock per copy (`set|node`). A rebuild holds it from choosing its
    /// second database name through the switch and the removal of the
    /// previous one, so two rebuilds of one copy in this process never share
    /// a name.
    copy_builds: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Test hooks: rebuilds inside the copy lock now, and the most at once.
    #[cfg(feature = "fault")]
    copy_builds_running: std::sync::Mutex<HashMap<String, u32>>,
    #[cfg(feature = "fault")]
    copy_builds_peak: std::sync::Mutex<HashMap<String, u32>>,
    /// Test hook: an entry a copy rejected once and rejects once more (the
    /// resend that confirms a refusal), keyed by copy slot.
    #[cfg(feature = "fault")]
    reject_again: std::sync::Mutex<HashMap<String, i64>>,
    /// Test hook: the most `_layout_item` rows one refill held at once.
    #[cfg(feature = "fault")]
    refill_page_peak: std::sync::atomic::AtomicUsize,
    /// Test hook: every item key a refill's `_layout_item` read returned a
    /// `body` for, in read order.
    #[cfg(feature = "fault")]
    refill_body_keys: std::sync::Mutex<Vec<i64>>,
    /// Test hooks: log size alerts, and row checks that found copies differ.
    #[cfg(feature = "fault")]
    log_alerts: std::sync::atomic::AtomicU64,
    #[cfg(feature = "fault")]
    row_mismatches: std::sync::atomic::AtomicU64,
}

/// `repl_node` as one read saw it: `(node_id, state, seconds in that state)`,
/// when the read ran, and whether a `repl_set`/`repl_copy` notice (or listener
/// reconnect) triggered it.
pub(crate) struct NodeSnap {
    pub rows: Vec<(String, String, f64)>,
    pub at: std::time::Instant,
    pub map_changed: bool,
}

/// What the cluster's one listener publishes. `notices` counts
/// `NOTIFY repl_map` (and listener reconnects, which may have missed some).
/// `nodes` is reloaded once per debounced notice burst and every
/// `REPL_MAP_RELOAD_MS`, so N layouts in one process cost one query per change,
/// not N.
struct MapWatch {
    notices: tokio::sync::watch::Sender<u64>,
    nodes: tokio::sync::watch::Sender<Arc<NodeSnap>>,
}

/// Maintenance sockets per node (H10, D4). Per-node throughput bound from one
/// process: 1 live entry at a time on the gated live socket (`conns`), plus up
/// to `MAINT_POOL_SIZE` concurrent maintenance/read queries on `maint_conns`.
pub(crate) const MAINT_POOL_SIZE: usize = 4;

/// The key of one read-only pool in `read_conns`: the node, then the
/// namespace its sockets signed in to. A node id is `[0-9]+`, so the separator
/// cannot be in either part.
fn read_pool_key(node_id: &str, namespace: &str) -> String {
    format!("{node_id}\u{1f}{namespace}")
}

struct MaintPool {
    url: String,
    conns: Mutex<Vec<Arc<Conn>>>,
    next: std::sync::atomic::AtomicUsize,
}

const LISTEN_BACKOFF: std::time::Duration = std::time::Duration::from_millis(250);
const MAP_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(200);

async fn run_map_watch(
    weak: std::sync::Weak<Inner>,
    pool: PgPool,
    notices: tokio::sync::watch::Sender<u64>,
    nodes: tokio::sync::watch::Sender<Arc<NodeSnap>>,
) {
    let publish_nodes =
        |pool: PgPool, nodes: tokio::sync::watch::Sender<Arc<NodeSnap>>, map_changed: bool| {
            #[cfg(feature = "fault")]
            if let Some(inner) = weak.upgrade() {
                inner
                    .node_loads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            async move {
                if let Ok(rows) = store::load_node_ages(&pool).await {
                    let _ = nodes.send(Arc::new(NodeSnap {
                        rows,
                        at: std::time::Instant::now(),
                        map_changed,
                    }));
                }
            }
        };
    let mut listener: Option<sqlx::postgres::PgListener> = None;
    let mut backoff = LISTEN_BACKOFF;
    publish_nodes(pool.clone(), nodes.clone(), true).await;
    loop {
        let Some(inner) = weak.upgrade() else {
            break;
        };
        let reload = inner.config.map_reload;
        drop(inner);
        let Some(active) = listener.as_mut() else {
            #[cfg(feature = "fault")]
            if let Some(inner) = weak.upgrade() {
                inner
                    .map_listens
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let connected = match sqlx::postgres::PgListener::connect_with(&pool).await {
                Ok(mut fresh) => fresh.listen("repl_map").await.is_ok().then_some(fresh),
                Err(_) => None,
            };
            match connected {
                Some(fresh) => {
                    listener = Some(fresh);
                    backoff = LISTEN_BACKOFF;
                    // Notices sent while no listener was up are lost: count
                    // this as one, so every subscriber reloads.
                    notices.send_modify(|n| *n += 1);
                    publish_nodes(pool.clone(), nodes.clone(), true).await;
                }
                None => {
                    tokio::time::sleep(backoff.min(reload.max(LISTEN_BACKOFF))).await;
                    backoff = (backoff * 2).min(reload.max(LISTEN_BACKOFF));
                }
            }
            continue;
        };
        tokio::select! {
            notice = active.recv() => {
                let Ok(first) = notice else {
                    listener = None;
                    continue;
                };
                let mut map_changed = matches!(first.payload(), "repl_set" | "repl_copy");
                // Debounce bursts (H16): drain notices for 200 ms, then read once.
                let deadline = tokio::time::Instant::now() + MAP_DEBOUNCE;
                loop {
                    match tokio::time::timeout_at(deadline, active.recv()).await {
                        Ok(Ok(more)) => {
                            if matches!(more.payload(), "repl_set" | "repl_copy") {
                                map_changed = true;
                            }
                        }
                        Ok(Err(_)) => {
                            listener = None;
                            break;
                        }
                        Err(_) => break,
                    }
                }
                notices.send_modify(|n| *n += 1);
                publish_nodes(pool.clone(), nodes.clone(), map_changed).await;
            }
            _ = tokio::time::sleep(reload) => publish_nodes(pool.clone(), nodes.clone(), false).await,
        }
    }
}

/// Where a test can stop a snapshot. Releasing one stage runs it to the next
/// stop, or through, when the stop is cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotStage {
    /// `L0` and its fence have been read. The target is unchanged.
    L0 = 1,
    /// The source export is in hand. The target is unchanged.
    Export = 2,
    /// The target database exists and is empty. Nothing has been imported.
    Empty = 3,
    /// `_repl:state` is the `L0` that was read. Catch-up has not started.
    State = 4,
}

/// A fault on one copy (one set on one node). Set only through the `fault`
/// feature's `Cluster::set_fault`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The copy applies the next entry, and the writer loses its reply.
    DropReplyOnce,
    /// Every send fails as a transport error, without reaching the copy.
    DropConnection,
    /// The next send fails as a transport error after 300 ms, so a newer lsn
    /// can be issued while it is in flight. The copy is not reached.
    DropConnectionSlowOnce,
    /// The copy rejects the next body once (an error that is not a guard
    /// reply). The resend that confirms a refusal applies it: a transient
    /// error, not a refusal (review M7).
    RejectBodyOnce,
    /// The copy refuses the next entry, as a real refusal does: it rejects
    /// that body and every later send of the same lsn (the resend that
    /// confirms the refusal, a catch-up replay) until the copy is rebuilt
    /// (a snapshot or a refill switches its database). The repair's resend
    /// after the rebuild applies.
    RejectEntry,
    /// `RejectEntry`, with the first rejection after 300 ms, so a newer lsn
    /// can be issued while it is in flight.
    RejectEntrySlow,
    /// The copy rejects every body.
    RejectBodyAlways,
    /// The copy rejects the next body after 300 ms, so a newer lsn can be
    /// issued while it is in flight.
    RejectBodySlowOnce,
    /// The next send fails with a resource error (disk full).
    ResourceOnce,
    /// Every send to this copy waits until the fault is cleared, then proceeds.
    /// The copy is not reached while the fault is set.
    HoldSend,
    /// `_repl:state` reads on this copy report the given `fence` value.
    StateFence(i64),
    /// `_repl:state` re-reads after fencing report a changed `applied_lsn`.
    StateMovingLsn,
    /// The copy's next snapshot export ends after its first bytes, as a
    /// source that dies mid-body does (scale-audit M16). The rebuild must
    /// fail and the copy keep its database.
    TruncateExport,
}

/// Held while one copy is rebuilt. Dropping it lets the next rebuild of that
/// copy choose its name.
pub(crate) struct CopyBuild {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    #[cfg(feature = "fault")]
    cluster: Cluster,
    #[cfg(feature = "fault")]
    key: String,
}

#[cfg(feature = "fault")]
impl Drop for CopyBuild {
    fn drop(&mut self) {
        let mut running = self
            .cluster
            .inner
            .copy_builds_running
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(n) = running.get_mut(&self.key) {
            *n = n.saturating_sub(1);
        }
    }
}

/// One snapshot or refill into one node. Dropping it frees the build slot:
/// the process permit, and the Postgres slot every process shares.
pub(crate) struct BuildSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    cluster: Cluster,
    node: String,
    /// `(slot, token)` in `repl_build`, and the task that renews it.
    shared: Option<(i32, i64, JoinHandle<()>)>,
}

impl Drop for BuildSlot {
    fn drop(&mut self) {
        if let Some((slot, token, renew)) = self.shared.take() {
            renew.abort();
            let pool = self.cluster.pool().clone();
            let node = self.node.clone();
            tokio::spawn(async move {
                if let Err(err) = store::release_build_slot(&pool, &node, slot, token).await {
                    eprintln!("surrealastic: release build slot {node}/{slot}: {err:#}");
                }
            });
        }
        let mut running = self
            .cluster
            .inner
            .builds_running
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(n) = running.get_mut(&self.node) {
            *n = n.saturating_sub(1);
        }
    }
}

impl Cluster {
    pub async fn connect(database_url: &str, config: Config) -> anyhow::Result<Self> {
        let acquire_timeout = (config.lease / 3).max(std::time::Duration::from_secs(1));
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(20)
            .acquire_timeout(acquire_timeout)
            .connect(database_url)
            .await
            .context("connect postgres")?;
        store::migrate(&pool).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                pool,
                config,
                map_watch: std::sync::OnceLock::new(),
                #[cfg(feature = "fault")]
                map_listens: std::sync::atomic::AtomicU64::new(0),
                #[cfg(feature = "fault")]
                node_loads: std::sync::atomic::AtomicU64::new(0),
                conns: Mutex::new(HashMap::new()),
                maint_conns: Mutex::new(HashMap::new()),
                read_conns: Mutex::new(HashMap::new()),
                maint_dials: std::sync::atomic::AtomicU64::new(0),
                #[cfg(feature = "fault")]
                slow_maintenance: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                fake_info_db: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                maint_sql_log: std::sync::Mutex::new(HashMap::new()),
                dials: std::sync::atomic::AtomicU64::new(0),
                dial_gate: crate::link::DialGate::default(),
                builds: std::sync::Mutex::new(HashMap::new()),
                builds_running: std::sync::Mutex::new(HashMap::new()),
                builds_peak: std::sync::Mutex::new(HashMap::new()),
                snapshots: std::sync::atomic::AtomicU64::new(0),
                refills: std::sync::atomic::AtomicU64::new(0),
                trims: std::sync::atomic::AtomicU64::new(0),
                snapshot_stop: std::sync::atomic::AtomicU8::new(0),
                snapshot_stage: std::sync::atomic::AtomicU8::new(0),
                snapshots_waiting: std::sync::atomic::AtomicU64::new(0),
                snapshot_dump: std::sync::atomic::AtomicU64::new(0),
                #[cfg(feature = "fault")]
                faults: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                held_states: std::sync::Mutex::new(std::collections::HashSet::new()),
                #[cfg(feature = "fault")]
                recheck_held: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "fault")]
                recheck_waiting: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "fault")]
                switch_held: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "fault")]
                switch_waiting: std::sync::atomic::AtomicBool::new(false),
                #[cfg(feature = "fault")]
                renew_failures: std::sync::atomic::AtomicU32::new(0),
                copy_builds: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                copy_builds_running: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                copy_builds_peak: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                reject_again: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                refill_page_peak: std::sync::atomic::AtomicUsize::new(0),
                #[cfg(feature = "fault")]
                refill_body_keys: std::sync::Mutex::new(Vec::new()),
                #[cfg(feature = "fault")]
                log_alerts: std::sync::atomic::AtomicU64::new(0),
                #[cfg(feature = "fault")]
                row_mismatches: std::sync::atomic::AtomicU64::new(0),
                #[cfg(feature = "fault")]
                copy_sends: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                hold_entered: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "fault")]
                versions: std::sync::Mutex::new(HashMap::new()),
            }),
        })
    }

    /// Wait for a free snapshot slot on `node`. The rest wait here.
    pub(crate) async fn build_slot(&self, node: &str) -> BuildSlot {
        let semaphore = {
            let mut builds = self
                .inner
                .builds
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let permits = self.inner.config.max_builds_per_node.max(1) as usize;
            Arc::clone(
                builds
                    .entry(node.to_string())
                    .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(permits))),
            )
        };
        let permit = semaphore
            .acquire_owned()
            .await
            .expect("build semaphore is never closed");
        let shared = self.shared_build_slot(node).await;
        let now = {
            let mut running = self
                .inner
                .builds_running
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let n = running.entry(node.to_string()).or_insert(0);
            *n += 1;
            *n
        };
        let mut peak = self
            .inner
            .builds_peak
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let slot = peak.entry(node.to_string()).or_insert(0);
        *slot = (*slot).max(now);
        BuildSlot {
            _permit: permit,
            cluster: self.clone(),
            node: node.to_string(),
            shared,
        }
    }

    /// A slot in `repl_build` for `node`, waited for while every slot is held
    /// by some process, and renewed until the `BuildSlot` drops (review M8,
    /// D11). A Postgres error does not stop the build: it runs on this
    /// process's cap alone, and the error is logged.
    async fn shared_build_slot(&self, node: &str) -> Option<(i32, i64, JoinHandle<()>)> {
        let slots = i32::try_from(self.inner.config.max_builds_per_node.max(1)).unwrap_or(1);
        // A held slot is renewed every third of this, so it can be short: a
        // slot whose holder crashed, or whose release did not run because its
        // runtime was shutting down, frees itself within 10 s.
        let ttl = self
            .inner
            .config
            .lease
            .min(std::time::Duration::from_secs(10));
        let holder = format!("pid-{}", std::process::id());
        let token = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
                % (i64::MAX as u128),
        )
        .unwrap_or(1)
            ^ i64::from(std::process::id());
        let mut wait = std::time::Duration::from_millis(100);
        let slot = loop {
            match store::take_build_slot(
                self.pool(),
                node,
                slots,
                &holder,
                token,
                ttl.as_secs_f64(),
            )
            .await
            {
                Ok(Some(slot)) => break slot,
                Ok(None) => {
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(std::time::Duration::from_secs(2));
                }
                Err(err) => {
                    eprintln!(
                        "surrealastic: build slot {node}: {err:#}; building on this process's cap"
                    );
                    return None;
                }
            }
        };
        let pool = self.pool().clone();
        let node_id = node.to_string();
        let renew = tokio::spawn(async move {
            loop {
                tokio::time::sleep(ttl / 3).await;
                match store::renew_build_slot(&pool, &node_id, slot, token, ttl.as_secs_f64()).await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("surrealastic: build slot {node_id}/{slot} expired while held");
                        return;
                    }
                    Err(err) => {
                        eprintln!("surrealastic: renew build slot {node_id}/{slot}: {err:#}")
                    }
                }
            }
        });
        Some((slot, token, renew))
    }

    /// The fault on this copy's next send, if any. A one-shot fault is used up.
    #[cfg(feature = "fault")]
    pub(crate) fn take_fault(&self, slot: &str) -> Option<Fault> {
        let mut faults = self
            .inner
            .faults
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let fault = faults.get(slot).copied()?;
        if matches!(
            fault,
            Fault::DropReplyOnce
                | Fault::DropConnectionSlowOnce
                | Fault::RejectBodyOnce
                | Fault::RejectBodySlowOnce
                | Fault::RejectEntry
                | Fault::RejectEntrySlow
                | Fault::ResourceOnce
        ) {
            faults.remove(slot);
        }
        Some(fault)
    }

    /// The fault still set on this copy, if any. `HoldSend` stays until cleared.
    #[cfg(feature = "fault")]
    pub(crate) fn peek_fault(&self, slot: &str) -> Option<Fault> {
        self.inner
            .faults
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(slot)
            .copied()
    }

    /// One send has begun waiting on `HoldSend`.
    #[cfg(feature = "fault")]
    pub(crate) fn note_hold(&self, slot: &str) {
        *self
            .inner
            .hold_entered
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entry(slot.to_string())
            .or_insert(0) += 1;
    }

    /// Test hook: sends to this copy that are waiting in `HoldSend`.
    #[cfg(feature = "fault")]
    pub fn hold_sends(&self, set_id: &str, node: &str) -> u64 {
        self.inner
            .hold_entered
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&crate::writer::copy_slot(set_id, node))
            .copied()
            .unwrap_or(0)
    }

    #[cfg(feature = "fault")]
    pub(crate) fn count_send(&self, slot: &str) {
        *self
            .inner
            .copy_sends
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entry(slot.to_string())
            .or_insert(0) += 1;
    }

    /// Test hook: the next `_repl:state` read on this node throws once.
    #[cfg(feature = "fault")]
    pub async fn fail_next_state(&self, node_id: &str, url: &str) -> anyhow::Result<()> {
        let conn = self.conn(node_id, url).await?;
        crate::link::fail_next_state(&conn);
        Ok(())
    }

    /// Test hook: `_repl:state` reads on this node fail until released, on
    /// every socket to it, including one dialed after a failed read. A claim
    /// then leaves the copy unseen instead of hanging (recover-5 H5).
    #[cfg(feature = "fault")]
    pub async fn hold_state(&self, node_id: &str, url: &str, hold: bool) -> anyhow::Result<()> {
        {
            let mut held = self
                .inner
                .held_states
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if hold {
                held.insert(node_id.to_string());
            } else {
                held.remove(node_id);
            }
        }
        let conn = self.conn(node_id, url).await?;
        crate::link::hold_state(&conn, hold);
        Ok(())
    }

    /// Test hook: `_repl:state` reads on this node wait until released.
    #[cfg(feature = "fault")]
    pub async fn block_state(&self, node_id: &str, url: &str, block: bool) -> anyhow::Result<()> {
        let conn = self.conn(node_id, url).await?;
        crate::link::block_state(&conn, block);
        Ok(())
    }

    /// Test hook: how many `_repl:state` reads waited on `block_state`.
    #[cfg(feature = "fault")]
    pub async fn block_state_hits(&self, node_id: &str, url: &str) -> anyhow::Result<u64> {
        let conn = self.conn(node_id, url).await?;
        Ok(crate::link::block_state_hits(&conn))
    }

    /// Test hook: put a fault on one copy's sends, or clear it with `None`.
    #[cfg(feature = "fault")]
    pub fn set_fault(&self, set_id: &str, node: &str, fault: Option<Fault>) {
        let slot = crate::writer::copy_slot(set_id, node);
        let mut faults = self
            .inner
            .faults
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        match fault {
            Some(fault) => {
                faults.insert(slot, fault);
            }
            None => {
                faults.remove(&slot);
            }
        }
    }

    /// Test hook: substitute the SurrealDB version string read for one copy.
    /// `None` reads the server again.
    #[cfg(feature = "fault")]
    pub fn set_version(&self, set_id: &str, node: &str, version: Option<&str>) {
        let slot = crate::writer::copy_slot(set_id, node);
        let mut versions = self
            .inner
            .versions
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        match version {
            Some(version) => {
                versions.insert(slot, version.to_string());
            }
            None => {
                versions.remove(&slot);
            }
        }
    }

    /// The substituted version, when a test set one.
    #[cfg(feature = "fault")]
    pub(crate) fn substituted_version(&self, set_id: &str, node: &str) -> Option<String> {
        self.inner
            .versions
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&crate::writer::copy_slot(set_id, node))
            .cloned()
    }

    /// Test hook: sends to one copy so far, live, resend, and catch-up.
    #[cfg(feature = "fault")]
    pub fn sends_to(&self, set_id: &str, node: &str) -> u64 {
        self.inner
            .copy_sends
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&crate::writer::copy_slot(set_id, node))
            .copied()
            .unwrap_or(0)
    }

    /// A snapshot passed the `L0` check and will rebuild the target.
    pub(crate) fn note_refill(&self) {
        self.inner
            .refills
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// One `DELETE _repl_log:..=N` on one copy.
    pub(crate) fn note_trim(&self) {
        self.inner
            .trims
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn note_snapshot(&self) {
        self.inner
            .snapshots
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Bytes in the export this snapshot is holding.
    pub(crate) fn note_dump(&self, bytes: u64) {
        self.inner
            .snapshot_dump
            .store(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook point: wait while this stage is the configured stop.
    /// A 20 ms poll; the layout test keeps that.
    pub(crate) async fn snapshot_hold_point(
        &self,
        stage: SnapshotStage,
        stopped: &std::sync::atomic::AtomicBool,
    ) -> bool {
        use std::sync::atomic::Ordering;
        let stage = stage as u8;
        if self.inner.snapshot_stop.load(Ordering::Relaxed) != stage {
            return true;
        }
        self.inner.snapshot_stage.store(stage, Ordering::Relaxed);
        self.inner.snapshots_waiting.fetch_add(1, Ordering::Relaxed);
        // A writer dropped while its snapshot is held stops here: the job
        // must not keep its build slot (review M8) for a test that is gone.
        let mut released = true;
        while self.inner.snapshot_stop.load(Ordering::Relaxed) == stage {
            if stopped.load(Ordering::Relaxed) {
                released = false;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.inner.snapshots_waiting.fetch_sub(1, Ordering::Relaxed);
        self.inner.snapshot_stage.store(0, Ordering::Relaxed);
        released
    }

    /// Test hook: leave a copy `failed` with `reason` (`divergent`, `version`,
    /// `refused_again`), as a previous writer would.
    #[cfg(feature = "fault")]
    pub async fn mark_failed(
        &self,
        set_id: &str,
        node_id: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        let reason = match reason {
            "divergent" => store::FailReason::Divergent,
            "version" => store::FailReason::Version,
            "refused_again" => store::FailReason::RefusedAgain,
            other => anyhow::bail!("unknown fail reason {other}"),
        };
        store::fail_copy_unfenced(self.pool(), set_id, node_id, reason).await?;
        Ok(())
    }

    /// Test hook: the next `count` lease renews fail as a Postgres error would.
    #[cfg(feature = "fault")]
    pub fn fail_renews(&self, count: u32) {
        self.inner
            .renew_failures
            .store(count, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook point: `true` when this renew should fail.
    #[cfg(feature = "fault")]
    pub(crate) fn take_renew_failure(&self) -> bool {
        self.inner
            .renew_failures
            .fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |left| left.checked_sub(1),
            )
            .is_ok()
    }

    /// Test hook point: a log size alert was logged.
    #[cfg(feature = "fault")]
    pub(crate) fn note_log_alert(&self) {
        self.inner
            .log_alerts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook point: a row check found a copy that differs.
    #[cfg(feature = "fault")]
    pub(crate) fn note_row_mismatch(&self) {
        self.inner
            .row_mismatches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook: row checks that found a copy differing.
    #[cfg(feature = "fault")]
    pub fn row_mismatches(&self) -> u64 {
        self.inner
            .row_mismatches
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: log size alerts logged.
    #[cfg(feature = "fault")]
    pub fn log_alerts(&self) -> u64 {
        self.inner
            .log_alerts
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook point: a refill holds `rows` items of one page.
    #[cfg(feature = "fault")]
    pub(crate) fn note_refill_page(&self, rows: usize) {
        self.inner
            .refill_page_peak
            .fetch_max(rows, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook: the most `_layout_item` rows a refill held at once.
    #[cfg(feature = "fault")]
    pub fn refill_page_peak(&self) -> usize {
        self.inner
            .refill_page_peak
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook point: a refill's `_layout_item` read returned the row of
    /// `key`, body included.
    #[cfg(feature = "fault")]
    pub(crate) fn note_refill_body(&self, key: i64) {
        self.inner
            .refill_body_keys
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(key);
    }

    /// Test hook: every item key a refill read returned a `body` for, in
    /// read order.
    #[cfg(feature = "fault")]
    pub fn refill_body_keys(&self) -> Vec<i64> {
        self.inner
            .refill_body_keys
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    /// Test hook point: a claim between its first fill pass and the recheck.
    #[cfg(feature = "fault")]
    pub(crate) async fn recheck_hold_point(&self) {
        use std::sync::atomic::Ordering;
        while self.inner.recheck_held.load(Ordering::Relaxed) {
            self.inner.recheck_waiting.store(true, Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.inner.recheck_waiting.store(false, Ordering::Relaxed);
    }

    /// Test hook: the next claim stops after its first fill pass, before the
    /// recheck, until released.
    #[cfg(feature = "fault")]
    pub fn hold_recheck(&self, held: bool) {
        self.inner
            .recheck_held
            .store(held, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook: a claim is waiting before its recheck.
    #[cfg(feature = "fault")]
    pub fn recheck_waiting(&self) -> bool {
        self.inner
            .recheck_waiting
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook point: a refill with its copies built, before the switch.
    #[cfg(feature = "fault")]
    pub(crate) async fn switch_hold_point(&self) {
        use std::sync::atomic::Ordering;
        while self.inner.switch_held.load(Ordering::Relaxed) {
            self.inner.switch_waiting.store(true, Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.inner.switch_waiting.store(false, Ordering::Relaxed);
    }

    /// Test hook: the next refill stops after it built its copies, before the
    /// switch, until released.
    #[cfg(feature = "fault")]
    pub fn hold_switch(&self, held: bool) {
        self.inner
            .switch_held
            .store(held, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test hook: a refill is waiting before its switch.
    #[cfg(feature = "fault")]
    pub fn switch_waiting(&self) -> bool {
        self.inner
            .switch_waiting
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: snapshots stop at `stage` until the stop moves or clears.
    /// `hold_snapshots(true)` is the `L0` stop.
    #[cfg(feature = "fault")]
    pub fn hold_snapshot_at(&self, stage: Option<SnapshotStage>) {
        self.inner.snapshot_stop.store(
            stage.map(|stage| stage as u8).unwrap_or(0),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Test hook: snapshots stop right after reading `L0` until released.
    #[cfg(feature = "fault")]
    pub fn hold_snapshots(&self, held: bool) {
        self.hold_snapshot_at(held.then_some(SnapshotStage::L0));
    }

    /// Test hook: the stage a snapshot is waiting at.
    #[cfg(feature = "fault")]
    pub fn snapshot_stage(&self) -> Option<SnapshotStage> {
        match self
            .inner
            .snapshot_stage
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            1 => Some(SnapshotStage::L0),
            2 => Some(SnapshotStage::Export),
            3 => Some(SnapshotStage::Empty),
            4 => Some(SnapshotStage::State),
            _ => None,
        }
    }

    /// Test hook: bytes in the export held at the `Export` stop.
    #[cfg(feature = "fault")]
    pub fn snapshot_dump(&self) -> u64 {
        self.inner
            .snapshot_dump
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: snapshots waiting at the hold point now.
    #[cfg(feature = "fault")]
    pub fn snapshots_waiting(&self) -> u64 {
        self.inner
            .snapshots_waiting
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: Postgres round trips through `set_copy_state` in this process.
    #[cfg(feature = "fault")]
    pub fn copy_state_writes(&self) -> u64 {
        store::copy_state_writes()
    }

    /// Test hook: the next `count` writes of a copy's state fail as a Postgres
    /// error would (review L9).
    #[cfg(feature = "fault")]
    pub fn fail_copy_states(&self, count: u64) {
        store::fail_copy_states(count);
    }

    /// Test hook: snapshots this process has started.
    #[cfg(feature = "fault")]
    pub fn snapshots(&self) -> u64 {
        self.inner
            .snapshots
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Shard copies emptied and refilled from the commit set.
    pub fn refills(&self) -> u64 {
        self.inner
            .refills
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Range deletes issued by retention, one per copy.
    pub fn trims(&self) -> u64 {
        self.inner.trims.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Queries sent to `database` by this process. Fault builds only.
    #[cfg(feature = "fault")]
    pub fn db_reads(&self, database: &str) -> u64 {
        let _ = self;
        crate::link::db_reads(database)
    }

    /// Test hook: the replies guarded writes got on this thread, as the text
    /// of every result, in bytes, and how many results they held (scale-audit
    /// M13). Fault builds only.
    #[cfg(feature = "fault")]
    pub fn reply_text_bytes(&self) -> u64 {
        let _ = self;
        crate::link::reply_text_bytes()
    }

    #[cfg(feature = "fault")]
    pub fn reply_results(&self) -> u64 {
        let _ = self;
        crate::link::reply_results()
    }

    /// Test hook: how many times the body rule ran on this thread, once per
    /// body it accepts or refuses (scale-audit M13). Fault builds only.
    #[cfg(feature = "fault")]
    pub fn accept_sql_calls(&self) -> u64 {
        let _ = self;
        crate::body::accept_sql_calls()
    }

    /// Test hook: most snapshots that ran into `node` at once.
    #[cfg(feature = "fault")]
    pub fn builds_peak(&self, node: &str) -> u32 {
        self.inner
            .builds_peak
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(node)
            .copied()
            .unwrap_or(0)
    }

    /// Test hook: snapshots running into `node` now.
    #[cfg(feature = "fault")]
    pub fn builds_running(&self, node: &str) -> u32 {
        self.inner
            .builds_running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(node)
            .copied()
            .unwrap_or(0)
    }

    /// Test hook: WebSocket connections this process has opened so far.
    #[cfg(feature = "fault")]
    pub fn dials(&self) -> u64 {
        self.inner.dials.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Wait until no other rebuild of this copy runs in this process, and hold
    /// that until the guard drops (review: two rebuilds of one copy). A
    /// rebuild reads the name the copy serves only after it holds this.
    pub(crate) async fn copy_build(&self, set_id: &str, node_id: &str) -> CopyBuild {
        let key = crate::writer::copy_slot(set_id, node_id);
        let lock = {
            let mut locks = self
                .inner
                .copy_builds
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            Arc::clone(
                locks
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let guard = lock.lock_owned().await;
        #[cfg(feature = "fault")]
        {
            let now = {
                let mut running = self
                    .inner
                    .copy_builds_running
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                let n = running.entry(key.clone()).or_insert(0);
                *n += 1;
                *n
            };
            let mut peak = self
                .inner
                .copy_builds_peak
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let top = peak.entry(key.clone()).or_insert(0);
            *top = (*top).max(now);
        }
        CopyBuild {
            _guard: guard,
            #[cfg(feature = "fault")]
            cluster: self.clone(),
            #[cfg(feature = "fault")]
            key,
        }
    }

    /// Test hook: the most rebuilds of one copy that ran at once.
    #[cfg(feature = "fault")]
    pub fn copy_builds_peak(&self, set_id: &str, node_id: &str) -> u32 {
        self.inner
            .copy_builds_peak
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&crate::writer::copy_slot(set_id, node_id))
            .copied()
            .unwrap_or(0)
    }

    /// Test hook point: the first rejection of `lsn` on this copy, so the
    /// resend that confirms the refusal is rejected too.
    #[cfg(feature = "fault")]
    pub(crate) fn note_rejected_entry(&self, slot: &str, lsn: i64) {
        self.inner
            .reject_again
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(slot.to_string(), lsn);
    }

    /// Test hook point: `true` for every send of the entry
    /// `note_rejected_entry` recorded on this copy, until it is rebuilt.
    #[cfg(feature = "fault")]
    pub(crate) fn take_rejected_entry(&self, slot: &str, lsn: i64) -> bool {
        self.inner
            .reject_again
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(slot)
            == Some(&lsn)
    }

    /// Test hook point: this copy was rebuilt, so the entry it refused applies.
    #[cfg(feature = "fault")]
    pub(crate) fn clear_rejected_entry(&self, slot: &str) {
        self.inner
            .reject_again
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(slot);
    }

    /// The node's live socket. A dial that did not answer within the probe
    /// interval is answered by that failure (scale-audit L8): for a first
    /// send, which fails at once instead of waiting out one dial each.
    pub async fn conn(&self, node_id: &str, url: &str) -> anyhow::Result<Arc<Conn>> {
        self.conn_with(node_id, url, false).await
    }

    /// [`Cluster::conn`] for a send that wants the copy's real answer (a
    /// resend, a catch-up's replay): it dials, whatever was kept for the node.
    pub(crate) async fn conn_fresh(&self, node_id: &str, url: &str) -> anyhow::Result<Arc<Conn>> {
        self.conn_with(node_id, url, true).await
    }

    async fn conn_with(&self, node_id: &str, url: &str, fresh: bool) -> anyhow::Result<Arc<Conn>> {
        let conn = crate::link::cached(
            &self.inner.conns,
            node_id,
            url,
            &self.inner.config,
            &self.inner.dials,
            &self.inner.dial_gate,
            fresh,
        )
        .await?;
        #[cfg(feature = "fault")]
        if self
            .inner
            .held_states
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .contains(node_id)
        {
            crate::link::hold_state(&conn, true);
        }
        Ok(conn)
    }

    /// The process's dials per node: one at a time per socket class, and an
    /// unanswered dial kept for a probe interval (scale-audit L8). The live
    /// sockets and the monitor's probe socket dial through it; the pools feed
    /// it and dial as they always did.
    pub(crate) fn dial_gate(&self) -> &crate::link::DialGate {
        &self.inner.dial_gate
    }

    /// A socket from `node_id`'s maintenance pool (at most `MAINT_POOL_SIZE`
    /// sockets per node). Prefers an idle socket, dials lazily up to the cap,
    /// and falls back to round-robin when all slots are busy (H10). Its
    /// unanswered dials are kept for the live sends (scale-audit L8).
    pub(crate) async fn maint_conn(&self, node_id: &str, url: &str) -> anyhow::Result<Arc<Conn>> {
        self.pooled(
            &self.inner.maint_conns,
            node_id,
            node_id,
            url,
            crate::link::Signin::Root,
        )
        .await
    }

    /// A socket from the read-only pool of `namespace` on `node_id` (at most
    /// `MAINT_POOL_SIZE` sockets per namespace), signed in as the namespace's
    /// reader (scale-audit M18). The router's reads; the same preference for
    /// an idle socket and the same cap as the maintenance pool.
    pub(crate) async fn read_conn(
        &self,
        node_id: &str,
        url: &str,
        namespace: &str,
    ) -> anyhow::Result<Arc<Conn>> {
        self.pooled(
            &self.inner.read_conns,
            &read_pool_key(node_id, namespace),
            node_id,
            url,
            crate::link::Signin::Reader { namespace },
        )
        .await
    }

    /// The maintenance pool's unanswered dial is kept for the live sends
    /// (scale-audit L8), and never answered to a pool caller: a pool caller
    /// has its own bound, and the moment the node is back it must be dialed.
    /// The router's read pools keep none: a read's own bound cancels its dial,
    /// and the router ejects the node itself. A pool dials its sockets
    /// concurrently, up to its cap, as it always did: one dial at a time here
    /// made a burst's reads finish late on one node and the router's latency
    /// ranking favour the other (`spread`, 667/333).
    async fn pooled(
        &self,
        map: &Mutex<HashMap<String, Arc<MaintPool>>>,
        key: &str,
        node_id: &str,
        url: &str,
        who: crate::link::Signin<'_>,
    ) -> anyhow::Result<Arc<Conn>> {
        let keep = matches!(who, crate::link::Signin::Root);
        let pool = {
            let mut map = map.lock().await;
            let replace = map.get(key).is_none_or(|p| p.url != url);
            if replace {
                let fresh = Arc::new(MaintPool {
                    url: url.to_string(),
                    conns: Mutex::new(Vec::new()),
                    next: std::sync::atomic::AtomicUsize::new(0),
                });
                map.insert(key.to_string(), Arc::clone(&fresh));
                fresh
            } else {
                Arc::clone(map.get(key).unwrap())
            }
        };
        {
            let conns = pool.conns.lock().await;
            if let Some(idle) = conns.iter().find(|c| c.is_idle()) {
                return Ok(Arc::clone(idle));
            }
            if conns.len() >= MAINT_POOL_SIZE {
                let idx =
                    pool.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % conns.len();
                return Ok(Arc::clone(&conns[idx]));
            }
        }
        let fresh = {
            let dialed =
                crate::link::dial_conn_as(url, &self.inner.config, who, &self.inner.maint_dials)
                    .await;
            if keep {
                self.inner.dial_gate.settled(
                    node_id,
                    url,
                    dialed.as_ref().err(),
                    std::time::Instant::now(),
                    self.inner.config.probe,
                );
            }
            dialed
        };
        let fresh = fresh?;
        let mut conns = pool.conns.lock().await;
        if conns.len() < MAINT_POOL_SIZE {
            conns.push(Arc::clone(&fresh));
            return Ok(fresh);
        }
        if let Some(idle) = conns.iter().find(|c| c.is_idle()) {
            return Ok(Arc::clone(idle));
        }
        let idx = pool.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % conns.len();
        Ok(Arc::clone(&conns[idx]))
    }

    /// Remove all maintenance sockets for `node_id` (e.g. after a link error
    /// or node restart), without touching the live write socket `conns`.
    pub(crate) async fn drop_maint_pool(&self, node_id: &str) {
        self.inner.maint_conns.lock().await.remove(node_id);
    }

    /// Remove every read-only socket of `node_id`, all namespaces (a link
    /// error or a node restart), without touching the live socket or the
    /// maintenance pool a catch-up holds.
    pub(crate) async fn drop_read_pools(&self, node_id: &str) {
        let prefix = read_pool_key(node_id, "");
        self.inner
            .read_conns
            .lock()
            .await
            .retain(|key, _| !key.starts_with(&prefix));
    }

    /// Remove one failed or timed-out maintenance socket from `node_id`'s pool.
    /// Does not touch other maintenance sockets or the live write socket.
    pub(crate) async fn drop_maint_conn(&self, node_id: &str, conn: &Arc<Conn>) {
        let pool = {
            let map = self.inner.maint_conns.lock().await;
            map.get(node_id).cloned()
        };
        if let Some(pool) = pool {
            let mut conns = pool.conns.lock().await;
            conns.retain(|c| !Arc::ptr_eq(c, conn));
        }
    }

    /// A maintenance query (`query_json`) on the maintenance pool for `node_id`,
    /// bounded to the probe's 400 ms. Any failure or timeout drops that
    /// connection: a cancelled query must not leave a socket mid-query. The
    /// socket that carries live writes is not touched (review L7, H10).
    pub(crate) async fn maint_json(
        &self,
        node_id: &str,
        url: &str,
        namespace: &str,
        database: &str,
        sql: &str,
    ) -> anyhow::Result<serde_json::Value> {
        let conn =
            match tokio::time::timeout(crate::layout::PROBE_DIAL, self.maint_conn(node_id, url))
                .await
            {
                Ok(Ok(conn)) => conn,
                Ok(Err(err)) => return Err(err),
                Err(_) => anyhow::bail!("maintenance read on {node_id} timed out"),
            };
        let run = async {
            #[cfg(feature = "fault")]
            if sql == "INFO FOR DB;" {
                let fake = self
                    .inner
                    .fake_info_db
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .get(node_id)
                    .cloned();
                if let Some(value) = fake {
                    return Ok(value);
                }
            }
            #[cfg(feature = "fault")]
            self.maintenance_delay(node_id).await;
            crate::link::query_json(&conn, namespace, database, sql).await
        };
        match tokio::time::timeout(crate::layout::PROBE_DIAL, run).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => {
                self.drop_maint_pool(node_id).await;
                Err(err)
            }
            Err(_) => {
                self.drop_maint_pool(node_id).await;
                anyhow::bail!("maintenance read on {node_id} timed out")
            }
        }
    }

    /// A maintenance statement (`raw`, checked) on the maintenance
    /// pool, with the same bound and the same drop on failure.
    pub(crate) async fn maint_raw(
        &self,
        node_id: &str,
        url: &str,
        namespace: &str,
        database: &str,
        sql: &str,
    ) -> anyhow::Result<String> {
        let conn =
            match tokio::time::timeout(crate::layout::PROBE_DIAL, self.maint_conn(node_id, url))
                .await
            {
                Ok(Ok(conn)) => conn,
                Ok(Err(err)) => return Err(err),
                Err(_) => anyhow::bail!("maintenance statement on {node_id} timed out"),
            };
        let run = async {
            #[cfg(feature = "fault")]
            {
                self.inner
                    .maint_sql_log
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .entry(node_id.to_string())
                    .or_default()
                    .push(sql.to_string());
            }
            #[cfg(feature = "fault")]
            self.maintenance_delay(node_id).await;
            crate::link::raw(&conn, namespace, database, sql).await
        };
        match tokio::time::timeout(crate::layout::PROBE_DIAL, run).await {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(err)) => {
                self.drop_maint_pool(node_id).await;
                Err(err)
            }
            Err(_) => {
                self.drop_maint_pool(node_id).await;
                anyhow::bail!("maintenance statement on {node_id} timed out")
            }
        }
    }

    #[cfg(feature = "fault")]
    async fn maintenance_delay(&self, node_id: &str) {
        let delay = self
            .inner
            .slow_maintenance
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(node_id)
            .copied();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
    }

    /// Test hook: maintenance queries to `node_id` wait `delay` first (past
    /// the 400 ms bound, they time out), or not at all with `None`.
    #[cfg(feature = "fault")]
    pub fn slow_maintenance(&self, node_id: &str, delay: Option<std::time::Duration>) {
        let mut slow = self
            .inner
            .slow_maintenance
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        match delay {
            Some(delay) => {
                slow.insert(node_id.to_string(), delay);
            }
            None => {
                slow.remove(node_id);
            }
        }
    }

    /// Test hook: dials of maintenance connections.
    #[cfg(feature = "fault")]
    pub fn maint_dials(&self) -> u64 {
        self.inner
            .maint_dials
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: make `maint_json(..., "INFO FOR DB;")` on `node_id` return
    /// `value` instead of querying the peer, or clear the override with `None`.
    #[cfg(feature = "fault")]
    pub fn set_fake_info_db(&self, node_id: &str, value: Option<serde_json::Value>) {
        let mut fake = self
            .inner
            .fake_info_db
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        match value {
            Some(value) => {
                fake.insert(node_id.to_string(), value);
            }
            None => {
                fake.remove(node_id);
            }
        }
    }

    /// Test hook: drain the SQL scripts sent to `node_id` through `maint_raw`.
    #[cfg(feature = "fault")]
    pub fn take_maint_sql(&self, node_id: &str) -> Vec<String> {
        self.inner
            .maint_sql_log
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(node_id)
            .unwrap_or_default()
    }

    pub async fn disconnect(&self, node_id: &str) {
        self.inner.conns.lock().await.remove(node_id);
        self.inner.maint_conns.lock().await.remove(node_id);
        self.drop_read_pools(node_id).await;
    }

    pub async fn upsert_node(
        &self,
        node_id: &str,
        pool: &str,
        url: &str,
        zone: &str,
        weight: i32,
        state: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO repl_node (node_id, pool, url, zone, weight, state)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (node_id) DO UPDATE
               SET pool = EXCLUDED.pool, url = EXCLUDED.url, zone = EXCLUDED.zone,
                   weight = EXCLUDED.weight, state = EXCLUDED.state, state_at = now()
               WHERE repl_node.state <> 'removed'",
        )
        .bind(node_id)
        .bind(pool)
        .bind(url)
        .bind(zone)
        .bind(weight)
        .bind(state)
        .execute(self.pool())
        .await
        .context("upsert node")?;
        Ok(())
    }

    pub async fn upsert_layout(&self, row: &crate::store::LayoutRow) -> anyhow::Result<()> {
        store::upsert_layout(self.pool(), row).await
    }

    pub async fn upsert_set(&self, set: &SetRow) -> anyhow::Result<()> {
        store::validate_set(set)?;
        store::ensure_lease(self.pool(), &set.lease).await?;
        sqlx::query(
            "INSERT INTO repl_set (set_id, pool, namespace, database, copies, ack, lease)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (set_id) DO UPDATE
               SET pool = EXCLUDED.pool, namespace = EXCLUDED.namespace,
                   database = EXCLUDED.database, copies = EXCLUDED.copies,
                   ack = EXCLUDED.ack, lease = EXCLUDED.lease",
        )
        .bind(&set.set_id)
        .bind(&set.pool)
        .bind(&set.namespace)
        .bind(&set.database)
        .bind(set.copies)
        .bind(set.ack)
        .bind(&set.lease)
        .execute(self.pool())
        .await
        .context("upsert set")?;
        Ok(())
    }

    pub async fn upsert_copy(
        &self,
        set_id: &str,
        node_id: &str,
        state: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO repl_copy (set_id, node_id, state, applied_lsn)
             VALUES ($1, $2, $3, 0)
             ON CONFLICT (set_id, node_id) DO UPDATE SET state = EXCLUDED.state",
        )
        .bind(set_id)
        .bind(node_id)
        .bind(state)
        .execute(self.pool())
        .await
        .context("upsert copy")?;
        Ok(())
    }

    pub async fn ensure(&self, set_id: &str) -> anyhow::Result<()> {
        let set = store::load_set(self.pool(), set_id).await?;
        let copies = store::load_copies(self.pool(), set_id).await?;
        for copy in copies {
            // C2's survivor rule: keep a failed/survivor copy's database
            // untouched (never rebuilt, never written to, never ensured).
            if copy.state == "failed" && copy.reason.as_deref() == Some("survivor") {
                continue;
            }
            // A paused node does not answer, and a stopped node refuses the
            // connection. Either way the other copies still get the tables.
            // The copy is ensured again when it is rebuilt or caught up.
            let conn = match tokio::time::timeout(
                crate::layout::PROBE_DIAL,
                self.conn(&copy.node_id, &copy.url),
            )
            .await
            {
                Ok(Ok(conn)) => conn,
                Ok(Err(_)) | Err(_) => continue,
            };
            match tokio::time::timeout(
                crate::layout::PROBE_DIAL,
                crate::link::ensure(&conn, &set.namespace, &copy.database),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err),
                Err(_) => continue,
            }
        }
        Ok(())
    }

    /// Claim `set`'s lease. `None` means another holder still has it.
    pub async fn claim(&self, set_id: &str, holder: &str) -> anyhow::Result<Option<Writer>> {
        self.claim_with(set_id, holder, None).await
    }

    /// Claim `set`'s lease and install `owner` before the read set is rebuilt.
    /// A commit-set snapshot during this claim can call `lost`.
    pub async fn claim_with(
        &self,
        set_id: &str,
        holder: &str,
        owner: Option<Arc<dyn crate::hooks::Owner>>,
    ) -> anyhow::Result<Option<Writer>> {
        let set = store::load_set(self.pool(), set_id).await?;
        store::ensure_lease(self.pool(), &set.lease).await?;
        let secs = self.config().lease.as_secs_f64();
        let Some((mut fence, mut until)) =
            store::claim_lease(self.pool(), &set.lease, holder, secs).await?
        else {
            return Ok(None);
        };
        let mut tries = 0;
        loop {
            match Writer::start(self.clone(), set_id, holder, fence, until, owner.clone()).await {
                Ok(writer) => return Ok(Some(writer)),
                Err(err) => {
                    (fence, until) = self
                        .fence_past(&set.lease, holder, fence, &err, &mut tries)
                        .await
                        .ok_or(err)?;
                }
            }
        }
    }

    /// A claim failed because a copy stores a higher fence than the lease
    /// gave it: Postgres was restored from an older backup (review L8). The
    /// stored fence is only a high-water mark. Raise this holder's fence past
    /// it and claim again; every holder the copies remember has a lower fence,
    /// so the next write fences it out. `None` when the error is anything
    /// else, the tries are spent, or the lease moved meanwhile.
    pub(crate) async fn fence_past(
        &self,
        lease: &str,
        holder: &str,
        fence: i64,
        err: &anyhow::Error,
        tries: &mut usize,
    ) -> Option<(i64, f64)> {
        let stored = crate::writer::stored_fence(err)?;
        *tries += 1;
        if *tries > crate::writer::FENCE_CATCH_UP_TRIES {
            return None;
        }
        eprintln!(
            "surrealastic: {lease}: a copy stores fence {stored}, above {fence}; raising it (Postgres restored?)"
        );
        store::raise_fence(self.pool(), lease, holder, fence, stored)
            .await
            .ok()
            .flatten()
    }

    pub async fn health(&self, set_id: &str) -> anyhow::Result<Health> {
        let set = store::load_set(self.pool(), set_id).await?;
        let copies = store::load_copies(self.pool(), set_id).await?;
        Ok(store::health_of(&set, &copies))
    }

    fn map_watch(&self) -> &MapWatch {
        self.inner.map_watch.get_or_init(|| {
            let (notices, _) = tokio::sync::watch::channel(0_u64);
            let (nodes, _) = tokio::sync::watch::channel(Arc::new(NodeSnap {
                rows: Vec::new(),
                at: std::time::Instant::now(),
                map_changed: false,
            }));
            tokio::spawn(run_map_watch(
                Arc::downgrade(&self.inner),
                self.inner.pool.clone(),
                notices.clone(),
                nodes.clone(),
            ));
            MapWatch { notices, nodes }
        })
    }

    /// Test hook: `LISTEN repl_map` connections this cluster opened.
    #[cfg(feature = "fault")]
    pub fn map_listens(&self) -> u64 {
        self.inner
            .map_listens
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Test hook: `repl_node` reads the cluster's listener ran.
    #[cfg(feature = "fault")]
    pub fn node_loads(&self) -> u64 {
        self.inner
            .node_loads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Counts `NOTIFY repl_map` on this cluster's one listener.
    pub(crate) fn map_notices(&self) -> tokio::sync::watch::Receiver<u64> {
        self.map_watch().notices.subscribe()
    }

    /// `repl_node` rows, reloaded on each notice and every `map_reload`.
    pub(crate) fn node_snapshots(&self) -> tokio::sync::watch::Receiver<Arc<NodeSnap>> {
        self.map_watch().nodes.subscribe()
    }

    /// Join a node (step 12). Its id is the next free value of
    /// `repl_node_seq`; ids are never reused. Every writer places copies on it
    /// where it is now a home.
    pub async fn join_node(
        &self,
        pool_name: &str,
        url: &str,
        zone: &str,
        weight: i32,
    ) -> anyhow::Result<String> {
        store::join_node(self.pool(), pool_name, url, zone, weight).await
    }

    /// Insert a node with a chosen id. Refused when the id has a row, even a
    /// `removed` one.
    pub async fn add_node(
        &self,
        node_id: &str,
        pool_name: &str,
        url: &str,
        zone: &str,
        weight: i32,
    ) -> anyhow::Result<()> {
        store::add_node(self.pool(), node_id, pool_name, url, zone, weight).await
    }

    /// Operator: drain a node. Its copies move to their next homes, then the
    /// monitor marks it `removed`.
    pub async fn drain_node(&self, node_id: &str) -> anyhow::Result<bool> {
        store::drain_node(self.pool(), node_id).await
    }

    /// Operator: a node is gone for good. Its replacements stay as homes.
    pub async fn remove_node(&self, node_id: &str) -> anyhow::Result<bool> {
        store::remove_node(self.pool(), node_id).await
    }

    /// Worst health of every set in `pool_name` (`graph` or `search`).
    pub async fn pool_health(&self, pool_name: &str) -> anyhow::Result<Health> {
        store::pool_health(self.pool(), pool_name).await
    }

    /// `(node_id, url, state)` of every node.
    pub async fn nodes(&self) -> anyhow::Result<Vec<(String, String, String)>> {
        store::load_nodes(self.pool()).await
    }

    pub async fn copies(&self, set_id: &str) -> anyhow::Result<Vec<CopyRow>> {
        store::load_copies(self.pool(), set_id).await
    }

    /// Database this node serves for the set stored under `set_database`.
    /// The set name itself when the copy has not been switched.
    pub async fn live_database(&self, node: &str, set_database: &str) -> String {
        store::live_database(self.pool(), node, set_database)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| set_database.to_string())
    }

    /// Lease-fenced `repl_copy.database` update. `false` when this holder no
    /// longer owns the fence: the live database is unchanged.
    pub async fn switch_copy_database(
        &self,
        set_id: &str,
        node: &str,
        database: &str,
        holder: &str,
        fence: i64,
    ) -> anyhow::Result<bool> {
        store::switch_copy_database(self.pool(), set_id, node, database, holder, fence).await
    }

    pub async fn fingerprint(&self, set_id: &str) -> anyhow::Result<Vec<String>> {
        store::copy_fingerprint(self.pool(), set_id).await
    }

    pub async fn expire_lease(&self, name: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE repl_lease SET lease_until = now() - interval '1 second' WHERE name = $1",
        )
        .bind(name)
        .execute(self.pool())
        .await
        .context("expire lease")?;
        Ok(())
    }

    #[cfg(feature = "fault")]
    pub async fn lease_fence(&self, name: &str) -> anyhow::Result<Option<i64>> {
        sqlx::query_scalar::<_, i64>("SELECT fence FROM repl_lease WHERE name = $1")
            .bind(name)
            .fetch_optional(self.pool())
            .await
            .context("read lease fence")
    }
}

/// Open a pool, create the layer tables, and close it.
pub async fn migrate(database_url: &str) -> anyhow::Result<()> {
    let pool = PgPool::connect(database_url)
        .await
        .context("connect postgres")?;
    store::migrate(&pool).await
}

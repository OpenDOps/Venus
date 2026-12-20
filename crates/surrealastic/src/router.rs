//! Cached map and the read path. A query does not read Postgres.
//! Pick, hedge, and failover stay inside one request.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::sync::{watch, Mutex};
use tokio::task::{AbortHandle, JoinHandle};

use crate::cluster::Cluster;
use crate::config::Speculative;
use crate::layout::{shard_for, shard_set_id, PartialShard, ReadOut};
use crate::store::{CopyRow, LayoutRow, SetRow};

const LATENCY_SAMPLES: usize = 32;
const EJECT_FOR: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
struct MapSnap {
    sets: HashMap<String, SetRow>,
    copies: HashMap<String, Vec<CopyRow>>,
    layouts: HashMap<String, LayoutRow>,
}

struct Cand {
    node_id: String,
}

struct NodeLoad {
    inflight: u32,
    samples: VecDeque<Duration>,
    p95: Duration,
}

impl Default for NodeLoad {
    fn default() -> Self {
        Self {
            inflight: 0,
            samples: VecDeque::new(),
            p95: Duration::ZERO,
        }
    }
}

/// Router. Clone shares the cache and the listen task.
/// The last drop stops that task.
pub struct Router {
    inner: Arc<Inner>,
}

struct Inner {
    cluster: Cluster,
    map: Mutex<MapSnap>,
    /// Last `store::map_fingerprint` loaded into `map`, so `refresh` skips
    /// `load_map` when nothing routing-relevant changed (H16).
    fingerprint: Mutex<Option<String>>,
    /// Per-node in-flight count and cached p95. Locked in node-id order.
    nodes: std::sync::Mutex<HashMap<String, Arc<std::sync::Mutex<NodeLoad>>>>,
    ejected: Mutex<HashMap<String, Instant>>,
    hits: Mutex<HashMap<String, u64>>,
    dials: Mutex<HashMap<String, u64>>,
    overrides: Mutex<HashMap<String, String>>,
    node_urls: Mutex<HashMap<String, String>>,
    dialed: Mutex<HashMap<String, String>>,
    hedges: AtomicU64,
    failovers: AtomicU64,
    blocked: watch::Sender<bool>,
    /// Test hook: while set, the map is not reloaded at all (notice or timer).
    frozen: AtomicBool,
    stop: AtomicBool,
    routers: AtomicUsize,
    task: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl Clone for Router {
    fn clone(&self) -> Self {
        self.inner.routers.fetch_add(1, Ordering::AcqRel);
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        if self.inner.routers.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        self.inner.stop.store(true, Ordering::Release);
        let task = self
            .inner
            .task
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        if let Some(task) = task {
            task.abort();
        }
    }
}

impl Router {
    /// Load the map, then reload on `NOTIFY repl_map` and on `map_reload`.
    pub async fn start(cluster: Cluster) -> anyhow::Result<Self> {
        let snap = load_map(cluster.pool()).await?;
        let (blocked, watch_rx) = watch::channel(false);
        let inner = Arc::new(Inner {
            cluster,
            map: Mutex::new(snap),
            fingerprint: Mutex::new(None),
            nodes: std::sync::Mutex::new(HashMap::new()),
            ejected: Mutex::new(HashMap::new()),
            hits: Mutex::new(HashMap::new()),
            dials: Mutex::new(HashMap::new()),
            overrides: Mutex::new(HashMap::new()),
            node_urls: Mutex::new(HashMap::new()),
            dialed: Mutex::new(HashMap::new()),
            hedges: AtomicU64::new(0),
            failovers: AtomicU64::new(0),
            blocked,
            frozen: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            routers: AtomicUsize::new(1),
            task: std::sync::Mutex::new(None),
        });
        let task = spawn_reload(Arc::clone(&inner), watch_rx);
        *inner.task.lock().unwrap_or_else(|err| err.into_inner()) = Some(task);
        Ok(Self { inner })
    }

    /// Stop applying `NOTIFY`. The timed reload still runs.
    pub fn block_notify(&self) {
        let _ = self.inner.blocked.send(true);
    }

    /// Test hook: keep the cached map as it is, ignoring notices and the
    /// timed reload, until `false`. A scenario that needs reads to meet copies
    /// the map still calls `in_sync` sets it around the race.
    #[cfg(feature = "fault")]
    pub fn freeze_map(&self, frozen: bool) {
        self.inner.frozen.store(frozen, Ordering::Relaxed);
    }

    /// Drop the Postgres pool. Reads keep using the cached map and open sockets.
    pub async fn close_store(&self) {
        self.inner.cluster.pool().close().await;
    }

    pub fn shard_timeout(&self) -> Duration {
        self.inner.cluster.config().shard_timeout
    }

    pub fn hydrate_budget(&self) -> Duration {
        self.inner.cluster.config().hydrate
    }

    pub fn hedges(&self) -> u64 {
        self.inner.hedges.load(Ordering::Relaxed)
    }

    pub fn failovers(&self) -> u64 {
        self.inner.failovers.load(Ordering::Relaxed)
    }

    pub async fn dials(&self, set_id: &str) -> u64 {
        self.inner
            .dials
            .lock()
            .await
            .get(set_id)
            .copied()
            .unwrap_or(0)
    }

    pub async fn node_hits(&self) -> HashMap<String, u64> {
        self.inner.hits.lock().await.clone()
    }

    /// In-sync copies the next read would consider, after ejections.
    pub async fn candidate_nodes(&self, set_id: &str) -> Vec<String> {
        self.eligible(set_id)
            .await
            .into_iter()
            .map(|c| c.node_id)
            .collect()
    }

    /// Node the next read of this set would try first.
    pub async fn first_choice(&self, set_id: &str) -> Option<String> {
        let cands = self.eligible(set_id).await;
        rank_copies(&self.inner, cands, false).into_iter().next()
    }

    /// Point every cached copy of this set at `url`. Postgres is not written.
    /// A map reload keeps the override. Both search nodes hold every shard, so a
    /// node pause cannot take one shard down.
    #[cfg(feature = "fault")]
    pub async fn testing_copy_urls(&self, set_id: &str, url: &str) {
        self.inner
            .overrides
            .lock()
            .await
            .insert(set_id.to_string(), url.to_string());
        *self.inner.fingerprint.lock().await = None;
        refresh(&self.inner).await;
    }

    /// Point one node's cached copies at `url`. Postgres is not written.
    /// A map reload keeps the override.
    #[cfg(feature = "fault")]
    pub async fn testing_node_url(&self, node_id: &str, url: &str) {
        self.inner
            .node_urls
            .lock()
            .await
            .insert(node_id.to_string(), url.to_string());
        *self.inner.fingerprint.lock().await = None;
        refresh(&self.inner).await;
    }

    /// Load the map again and drop test URL overrides. A failed load keeps the previous one.
    pub async fn reload(&self) {
        self.inner.overrides.lock().await.clear();
        self.inner.node_urls.lock().await.clear();
        *self.inner.fingerprint.lock().await = None;
        refresh(&self.inner).await;
    }

    /// Clear pick counters so a scenario starts from an even pair.
    pub async fn testing_reset(&self) {
        clear_nodes(&self.inner);
        self.inner.hits.lock().await.clear();
        self.inner.dials.lock().await.clear();
        self.inner.ejected.lock().await.clear();
        self.inner.hedges.store(0, Ordering::Relaxed);
        self.inner.failovers.store(0, Ordering::Relaxed);
    }

    /// Pin how many requests a node already has in flight. Tests use this so
    /// the slower copy is chosen first.
    pub async fn testing_inflight(&self, node_id: &str, n: u32) {
        lock_load(&node_load(&self.inner, node_id)).inflight = n;
    }

    /// Requests this node currently has in flight.
    pub fn testing_load(&self, node_id: &str) -> u32 {
        lock_load(&node_load(&self.inner, node_id)).inflight
    }

    /// The one search set `key % shard_count` names. `shard_count_next` is ignored.
    pub async fn set_for_key(&self, db_id: &str, key: i64) -> anyhow::Result<String> {
        let snap = self.inner.map.lock().await;
        let layout = snap.layouts.get(db_id).context("unknown layout")?.clone();
        let shard = shard_for(key, layout.shard_count)?;
        Ok(shard_set_id(&layout.db_id, layout.epoch, shard))
    }

    /// Read one set. `min_commit` checks `_layout:cursor`. `min_lsn` checks `_repl:state`.
    /// The statement is one `SELECT` that writes nothing (`accept_read`), and
    /// it travels on a socket signed in as the namespace's reader: refused
    /// before it is sent here, refused by the engine past that (scale-audit M18).
    /// The reply is JSON, the value the engine's result converted to: it is
    /// not formatted back to text for the caller to parse (scale-audit L12).
    pub async fn read_set(
        &self,
        set_id: &str,
        query: &str,
        min_commit: Option<i64>,
        min_lsn: Option<i64>,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        crate::layout::accept_read(query).map_err(|err| format!("{err:#}"))?;
        *self
            .inner
            .dials
            .lock()
            .await
            .entry(set_id.to_string())
            .or_insert(0) += 1;
        let eligible = self.eligible(set_id).await;
        let cands = rank_copies(&self.inner, eligible, true);
        if cands.is_empty() {
            return Err("behind".to_string());
        }
        let script = guarded(query, min_commit, min_lsn);
        let primary = cands[0].clone();
        let second = cands.get(1).cloned();
        let mut flight = Flight::arm(Arc::clone(&self.inner), primary.clone());
        let mut backup: Option<Backup> = None;
        let send_hedge = self.inner.cluster.config().speculative == Speculative::Hedge;
        let delay = self.hedge_after(&primary).await;
        let started = Instant::now();
        let first = self.spawn_query(set_id, primary.clone(), script.clone());
        flight.watch(&first);
        tokio::pin!(first);
        let mut hedge: Option<JoinHandle<Result<serde_json::Value, QueryErr>>> = None;
        let mut hedge_failed = false;
        let mut primary_open = true;
        loop {
            let left = timeout.saturating_sub(started.elapsed());
            if left.is_zero() {
                self.stop_read(
                    &mut flight,
                    &mut primary_open,
                    &mut first,
                    &mut hedge,
                    &mut backup,
                    &primary,
                    &second,
                )
                .await;
                return Err("timeout".to_string());
            }
            let until_hedge = delay.saturating_sub(started.elapsed());
            tokio::select! {
                biased;
                result = &mut first, if primary_open => {
                    primary_open = false;
                    flight.settle();
                    match result {
                        Ok(Ok(value)) => {
                            self.note_hit(&primary, started.elapsed()).await;
                            if let Some(task) = hedge.as_ref() {
                                task.abort();
                            }
                            backup.take();
                            return Ok(value);
                        }
                        Ok(Err(err)) => {
                            if err.kind == FailKind::Statement {
                                return Err(err.reason());
                            }
                            self.finish_err(&primary, err.kind).await;
                            if hedge.is_none() {
                                if hedge_failed {
                                    return Err(err.reason());
                                }
                                let Some(other) = second.clone() else {
                                    return Err(err.reason());
                                };
                                self.inner.failovers.fetch_add(1, Ordering::Relaxed);
                                backup = Some(Backup::arm(Arc::clone(&self.inner), other.clone()));
                                let task = self.spawn_query(set_id, other, script.clone());
                                flight.watch(&task);
                                hedge = Some(task);
                            }
                        }
                        Err(_) => {
                            self.eject(&primary).await;
                            self.drop_node(&primary).await;
                            return Err("timeout".to_string());
                        }
                    }
                }
                result = async { hedge.as_mut().unwrap().await }, if hedge.is_some() => {
                    let result = result;
                    hedge = None;
                    match result {
                        Ok(Ok(value)) => {
                            first.abort();
                            if primary_open {
                                flight.settle();
                                self.drop_node(&primary).await;
                            }
                            if let Some(held) = backup.as_ref() {
                                self.note_hit(&held.node, held.sample()).await;
                            }
                            backup.take();
                            return Ok(value);
                        }
                        Ok(Err(err)) => {
                            if err.kind != FailKind::Statement {
                                if let Some(held) = backup.as_ref() {
                                    self.finish_err(&held.node, err.kind).await;
                                }
                            }
                            backup.take();
                            hedge_failed = true;
                            if !primary_open {
                                return Err(err.reason());
                            }
                        }
                        Err(_) => {
                            if let Some(held) = backup.as_ref() {
                                self.eject(&held.node).await;
                                self.drop_node(&held.node).await;
                            }
                            backup.take();
                            hedge_failed = true;
                            if !primary_open {
                                return Err("timeout".to_string());
                            }
                        }
                    }
                }
                _ = tokio::time::sleep(until_hedge), if send_hedge && hedge.is_none() && !hedge_failed && second.is_some() => {
                    let other = second.clone().unwrap();
                    self.inner.hedges.fetch_add(1, Ordering::Relaxed);
                    backup = Some(Backup::arm(Arc::clone(&self.inner), other.clone()));
                    let task = self.spawn_query(set_id, other, script.clone());
                    flight.watch(&task);
                    hedge = Some(task);
                }
                _ = tokio::time::sleep(left) => {
                    self.stop_read(
                        &mut flight,
                        &mut primary_open,
                        &mut first,
                        &mut hedge,
                        &mut backup,
                        &primary,
                        &second,
                    )
                    .await;
                    return Err("timeout".to_string());
                }
            }
        }
    }

    /// Read the layout. A key limits the read to `key % shard_count`.
    pub async fn read_layout(
        &self,
        db_id: &str,
        query: &str,
        min_commit: Option<i64>,
        key: Option<i64>,
        timeout: Duration,
    ) -> anyhow::Result<ReadOut> {
        let layout = {
            let snap = self.inner.map.lock().await;
            snap.layouts.get(db_id).context("unknown layout")?.clone()
        };
        let shards = match key {
            Some(key) => vec![shard_for(key, layout.shard_count)?],
            None => {
                if layout.shard_count < 1 {
                    anyhow::bail!(
                        "layout {} has invalid shard_count {} (must be >= 1)",
                        layout.db_id,
                        layout.shard_count
                    );
                }
                (0..layout.shard_count).collect()
            }
        };
        let mut pending = tokio::task::JoinSet::new();
        for shard in shards {
            let set_id = shard_set_id(&layout.db_id, layout.epoch, shard);
            let query = query.to_string();
            let router = self.clone();
            pending.spawn(async move {
                let result = router
                    .read_set(&set_id, &query, min_commit, None, timeout)
                    .await;
                (shard, result)
            });
        }
        let mut rows = String::new();
        let mut partial = Vec::new();
        while let Some(joined) = pending.join_next().await {
            match joined {
                // One reply per shard, one text line each: `ReadOut` is the
                // shards' rows as text, as `Layout::read` gives them.
                Ok((_, Ok(value))) => {
                    rows.push_str(&value.to_string());
                    rows.push('\n');
                }
                Ok((shard, Err(why))) => partial.push(PartialShard { shard, reason: why }),
                Err(_) => {}
            }
        }
        Ok(ReadOut { rows, partial })
    }

    fn spawn_query(
        &self,
        set_id: &str,
        node: String,
        script: String,
    ) -> JoinHandle<Result<serde_json::Value, QueryErr>> {
        let cluster = self.inner.cluster.clone();
        let map = Arc::clone(&self.inner);
        let set_id = set_id.to_string();
        tokio::spawn(async move {
            let (url, namespace, database) = {
                let snap = map.map.lock().await;
                let set = snap
                    .sets
                    .get(&set_id)
                    .context("unknown set")
                    .map_err(|e| QueryErr {
                        kind: FailKind::Statement,
                        text: e.to_string(),
                    })?;
                let copy = snap
                    .copies
                    .get(&set_id)
                    .and_then(|copies| copies.iter().find(|c| c.node_id == node))
                    .ok_or_else(|| QueryErr {
                        kind: FailKind::Statement,
                        text: "unknown copy".to_string(),
                    })?;
                let database = if copy.database.is_empty() {
                    set.database.clone()
                } else {
                    copy.database.clone()
                };
                (copy.url.clone(), set.namespace.clone(), database)
            };
            let _ = map.dialed.lock().await.insert(node.clone(), url.clone());
            let mut retried = false;
            loop {
                let conn = cluster
                    .read_conn(&node, &url, &namespace)
                    .await
                    .map_err(|err| QueryErr {
                        kind: fail_kind_error(&err),
                        text: format!("{err:#}"),
                    })?;
                match crate::link::query_json_last(&conn, &namespace, &database, &script).await {
                    Ok(value) => return Ok(value),
                    Err(err) => {
                        let kind = fail_kind_error(&err);
                        let text = format!("{err:#}");
                        if kind == FailKind::Link {
                            map.dialed.lock().await.remove(&node);
                            cluster.drop_read_pools(&node).await;
                            if !retried {
                                retried = true;
                                continue;
                            }
                        }
                        return Err(QueryErr { kind, text });
                    }
                }
            }
        })
    }

    async fn eligible(&self, set_id: &str) -> Vec<Cand> {
        let snap = self.inner.map.lock().await;
        let Some(copies) = snap.copies.get(set_id) else {
            return Vec::new();
        };
        let now = Instant::now();
        let ejected = self.inner.ejected.lock().await;
        let live = |copy: &CopyRow| {
            if copy.state != "in_sync" {
                return false;
            }
            if let Some(until) = ejected.get(&copy.node_id) {
                if *until > now {
                    return false;
                }
            }
            true
        };
        let up: Vec<Cand> = copies
            .iter()
            .filter(|c| live(c) && c.node_state == "up")
            .map(cand)
            .collect();
        if !up.is_empty() {
            return up;
        }
        copies
            .iter()
            .filter(|c| live(c) && c.node_state == "suspect")
            .map(cand)
            .collect()
    }

    async fn hedge_after(&self, node: &str) -> Duration {
        let seen = lock_load(&node_load(&self.inner, node)).p95;
        hedge_delay(seen, self.inner.cluster.config().hedge_floor)
    }

    async fn note_hit(&self, node: &str, took: Duration) {
        *self
            .inner
            .hits
            .lock()
            .await
            .entry(node.to_string())
            .or_insert(0) += 1;
        let held = node_load(&self.inner, node);
        let mut load = lock_load(&held);
        load.p95 = remember_sample(&mut load.samples, took);
    }

    async fn finish_err(&self, node: &str, kind: FailKind) {
        if kind == FailKind::Link {
            self.eject(node).await;
            self.drop_node(node).await;
        }
    }

    async fn eject(&self, node: &str) {
        self.inner
            .ejected
            .lock()
            .await
            .insert(node.to_string(), Instant::now() + EJECT_FOR);
    }

    async fn drop_node(&self, node: &str) {
        // Eject for routing only (H10, D4): never disconnect the live write
        // socket that writer lanes use, nor the maintenance sockets a catch-up
        // or a refill holds. Drop this node's read-only sockets so a node
        // restart does not leave dead sockets in the pool the router reads on.
        self.inner.dialed.lock().await.remove(node);
        self.inner.cluster.drop_read_pools(node).await;
    }

    async fn stop_read(
        &self,
        flight: &mut Flight,
        primary_open: &mut bool,
        first: &mut std::pin::Pin<&mut JoinHandle<Result<serde_json::Value, QueryErr>>>,
        hedge: &mut Option<JoinHandle<Result<serde_json::Value, QueryErr>>>,
        backup: &mut Option<Backup>,
        primary: &str,
        second: &Option<String>,
    ) {
        backup.take();
        let open = *primary_open;
        if open {
            flight.settle();
            *primary_open = false;
        }
        first.abort();
        if let Some(task) = hedge.as_ref() {
            task.abort();
        }
        if open {
            self.eject(primary).await;
            self.drop_node(primary).await;
        }
        if hedge.is_some() {
            if let Some(other) = second {
                self.eject(other).await;
                self.drop_node(other).await;
            }
        }
    }
}

/// Decrements in-flight and aborts the read if the caller drops it.
struct Flight {
    inner: Arc<Inner>,
    node: String,
    live: bool,
    tasks: Vec<AbortHandle>,
}

impl Flight {
    fn arm(inner: Arc<Inner>, node: String) -> Self {
        Self {
            inner,
            node,
            live: true,
            tasks: Vec::new(),
        }
    }

    fn watch(&mut self, task: &JoinHandle<Result<serde_json::Value, QueryErr>>) {
        self.tasks.push(task.abort_handle());
    }

    fn settle(&mut self) {
        if self.live {
            self.live = false;
            bump_sync(&self.inner, &self.node, -1);
        }
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.settle();
    }
}

/// The second copy of one read. Its in-flight count and its latency sample
/// start when this copy is sent, and the count drops when the send ends.
struct Backup {
    inner: Arc<Inner>,
    node: String,
    started: Instant,
    live: bool,
}

impl Backup {
    fn arm(inner: Arc<Inner>, node: String) -> Self {
        bump_sync(&inner, &node, 1);
        Self {
            inner,
            node,
            started: Instant::now(),
            live: true,
        }
    }

    fn sample(&self) -> Duration {
        copy_sample(self.started, Instant::now())
    }

    fn release(&mut self) {
        if self.live {
            self.live = false;
            bump_sync(&self.inner, &self.node, -1);
        }
    }
}

impl Drop for Backup {
    fn drop(&mut self) {
        self.release();
    }
}

fn lock_load(node: &std::sync::Mutex<NodeLoad>) -> std::sync::MutexGuard<'_, NodeLoad> {
    node.lock().unwrap_or_else(|err| err.into_inner())
}

fn node_load(inner: &Inner, node: &str) -> Arc<std::sync::Mutex<NodeLoad>> {
    let mut nodes = inner.nodes.lock().unwrap_or_else(|err| err.into_inner());
    nodes
        .entry(node.to_string())
        .or_insert_with(|| Arc::new(std::sync::Mutex::new(NodeLoad::default())))
        .clone()
}

fn node_arcs(inner: &Inner, ids: &[String]) -> Vec<Arc<std::sync::Mutex<NodeLoad>>> {
    let mut nodes = inner.nodes.lock().unwrap_or_else(|err| err.into_inner());
    ids.iter()
        .map(|id| {
            nodes
                .entry(id.clone())
                .or_insert_with(|| Arc::new(std::sync::Mutex::new(NodeLoad::default())))
                .clone()
        })
        .collect()
}

fn sorted_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut ids: Vec<String> = ids.into_iter().collect();
    ids.sort_by(|a, b| crate::store::cmp_node_id(a, b));
    ids.dedup();
    ids
}

fn clear_nodes(inner: &Inner) {
    let nodes = inner.nodes.lock().unwrap_or_else(|err| err.into_inner());
    let ids = sorted_ids(nodes.keys().cloned());
    let arcs: Vec<_> = ids.iter().filter_map(|id| nodes.get(id).cloned()).collect();
    drop(nodes);
    for arc in arcs {
        let mut load = lock_load(&arc);
        load.inflight = 0;
        load.samples.clear();
        load.p95 = Duration::ZERO;
    }
}

/// Read in-flight and cached p95 under each node's lock, in node-id order.
/// `reserve` increments the winner before those locks are released.
fn rank_copies(inner: &Inner, cands: Vec<Cand>, reserve: bool) -> Vec<String> {
    let ids = sorted_ids(cands.iter().map(|cand| cand.node_id.clone()));
    let arcs = node_arcs(inner, &ids);
    let mut guards: Vec<_> = arcs.iter().map(|arc| lock_load(arc)).collect();
    let mut loads = HashMap::new();
    for (id, guard) in ids.iter().zip(guards.iter()) {
        loads.insert(
            id.clone(),
            NodeLoad {
                inflight: guard.inflight,
                samples: VecDeque::new(),
                p95: guard.p95,
            },
        );
    }
    let ordered = order_loads(&mut loads, cands, reserve, shuffle_copies);
    for (guard, id) in guards.iter_mut().zip(ids.iter()) {
        if let Some(load) = loads.get(id) {
            guard.inflight = load.inflight;
        }
    }
    ordered
}

fn bump_sync(inner: &Inner, node: &str, delta: i32) {
    let held = node_load(inner, node);
    let mut load = lock_load(&held);
    if delta < 0 {
        load.inflight = load.inflight.saturating_sub((-delta) as u32);
    } else {
        load.inflight = load.inflight.saturating_add(delta as u32);
    }
}

fn cand(copy: &CopyRow) -> Cand {
    Cand {
        node_id: copy.node_id.clone(),
    }
}

/// Two eligible copies, then in-flight, then cached p95, then node id inside that pair.
fn pick_pair(
    mut cands: Vec<Cand>,
    inflight: &HashMap<String, u32>,
    p95s: &HashMap<String, Duration>,
    choose: impl FnOnce(&mut [Cand]),
) -> Vec<String> {
    if cands.len() > 2 {
        choose(&mut cands);
        cands.truncate(2);
    }
    cands.sort_by(|a, b| {
        let load = inflight
            .get(&a.node_id)
            .copied()
            .unwrap_or(0)
            .cmp(&inflight.get(&b.node_id).copied().unwrap_or(0));
        if load != std::cmp::Ordering::Equal {
            return load;
        }
        let left = p95s.get(&a.node_id).copied().unwrap_or(Duration::ZERO);
        let right = p95s.get(&b.node_id).copied().unwrap_or(Duration::ZERO);
        left.cmp(&right)
            .then_with(|| crate::store::cmp_node_id(&a.node_id, &b.node_id))
    });
    cands.into_iter().map(|c| c.node_id).collect()
}

/// Order the pair from cached counts. `reserve` increments only the winner.
fn order_loads(
    loads: &mut HashMap<String, NodeLoad>,
    cands: Vec<Cand>,
    reserve: bool,
    choose: impl FnOnce(&mut [Cand]),
) -> Vec<String> {
    let inflight = loads
        .iter()
        .map(|(id, load)| (id.clone(), load.inflight))
        .collect();
    let p95s = loads
        .iter()
        .map(|(id, load)| (id.clone(), load.p95))
        .collect();
    let ordered = pick_pair(cands, &inflight, &p95s, choose);
    if reserve {
        if let Some(winner) = ordered.first() {
            if let Some(load) = loads.get_mut(winner) {
                load.inflight = load.inflight.saturating_add(1);
            }
        }
    }
    ordered
}

fn remember_sample(samples: &mut VecDeque<Duration>, took: Duration) -> Duration {
    samples.push_back(took);
    if samples.len() > LATENCY_SAMPLES {
        samples.pop_front();
    }
    p95(Some(samples))
}

fn hedge_delay(seen: Duration, floor: Duration) -> Duration {
    if seen == Duration::ZERO {
        floor
    } else {
        seen.max(floor)
    }
}

fn shuffle_copies(cands: &mut [Cand]) {
    let mut state = SHUFFLE.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    for i in (1..cands.len()).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let j = (state >> 33) as usize % (i + 1);
        cands.swap(i, j);
    }
}

static SHUFFLE: AtomicU64 = AtomicU64::new(0x6a09_e667_f3bc_c909);

/// Time from this copy's own send, not from the start of the read.
fn copy_sample(started: Instant, now: Instant) -> Duration {
    now.saturating_duration_since(started)
}

#[cfg(test)]
fn begin_inflight(map: &mut HashMap<String, u32>, node: &str) {
    *map.entry(node.to_string()).or_insert(0) += 1;
}

#[cfg(test)]
fn end_inflight(map: &mut HashMap<String, u32>, node: &str) {
    if let Some(slot) = map.get_mut(node) {
        *slot = slot.saturating_sub(1);
    }
}

fn p95(samples: Option<&VecDeque<Duration>>) -> Duration {
    let Some(samples) = samples else {
        return Duration::ZERO;
    };
    if samples.is_empty() {
        return Duration::ZERO;
    }
    let mut owned: Vec<Duration> = samples.iter().copied().collect();
    owned.sort();
    let index = ((owned.len() - 1) as f64 * 0.95).round() as usize;
    owned[index.min(owned.len() - 1)]
}

fn guarded(query: &str, min_commit: Option<i64>, min_lsn: Option<i64>) -> String {
    let mut prelude = String::new();
    if let Some(min) = min_commit {
        prelude.push_str(&format!(
            "LET $commit = (SELECT VALUE commit FROM _layout:cursor)[0] ?? 0; IF type::int($commit) < {min} {{ THROW \"behind\"; }}; "
        ));
    }
    if let Some(lsn) = min_lsn {
        prelude.push_str(&format!(
            "LET $applied = (SELECT VALUE applied_lsn FROM _repl:state)[0] ?? 0; IF type::int($applied) < {lsn} {{ THROW \"behind\"; }}; "
        ));
    }
    prelude.push_str(query);
    prelude
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailKind {
    Behind,
    Link,
    Statement,
}

struct QueryErr {
    kind: FailKind,
    text: String,
}

impl QueryErr {
    fn reason(self) -> String {
        match self.kind {
            FailKind::Behind => "behind".to_string(),
            FailKind::Link => "timeout".to_string(),
            FailKind::Statement => self.text,
        }
    }
}

fn fail_kind_error(err: &anyhow::Error) -> FailKind {
    // The node answered the sign-in with a refusal: it is up, and neither an
    // ejection nor another copy helps. The caller gets the reason (scale-audit M18).
    if crate::link::signin_refused(err) {
        return FailKind::Statement;
    }
    if let Some(send) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::link::SendError>())
    {
        return match send {
            crate::link::SendError::Transport(_) | crate::link::SendError::Resource(_) => {
                FailKind::Link
            }
            crate::link::SendError::Body(body) => {
                let lower = format!("{body:#}").to_ascii_lowercase();
                if lower.contains("behind") {
                    FailKind::Behind
                } else if database_missing(&lower) {
                    FailKind::Link
                } else {
                    FailKind::Statement
                }
            }
        };
    }
    fail_kind(&format!("{err:#}"))
}

fn fail_kind(err: &str) -> FailKind {
    let lower = err.to_ascii_lowercase();
    if lower.contains("parse error") || lower.contains("unexpected token") {
        return FailKind::Statement;
    }
    if is_link(&lower) {
        return FailKind::Link;
    }
    if lower.contains("behind") {
        return FailKind::Behind;
    }
    if lower.contains("an error occurred") {
        return FailKind::Statement;
    }
    FailKind::Statement
}

fn is_link(lower: &str) -> bool {
    [
        "timed out",
        "timeout",
        "connection",
        "os error",
        "refused",
        "reset",
        "closed",
        "transport",
        "websocket",
        "ws ",
        "wss ",
        "signin",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || database_missing(lower)
}

/// The engine's reply to a statement on a database that is not there: `The
/// database 'x' does not exist` (its strict mode; scale-audit M14). The copy
/// switched to another database and this router's map still names the old
/// one, so the copy is ejected and the read fails over. Only that sentence: a
/// table the statement names that is not there is the statement's error, on
/// every copy.
fn database_missing(lower: &str) -> bool {
    lower.split("the database '").skip(1).any(|tail| {
        tail.find('\'')
            .is_some_and(|end| tail[end..].starts_with("' does not exist"))
    })
}

#[cfg(test)]
fn reason(err: &str) -> String {
    match fail_kind(err) {
        FailKind::Behind => "behind".to_string(),
        FailKind::Link => "timeout".to_string(),
        FailKind::Statement => err.to_string(),
    }
}

/// Reload the map on each `NOTIFY repl_map` from the cluster's one listener
/// (monitor review M2), and every `REPL_MAP_RELOAD_MS` in case one is missed.
/// While `blocked`, only the timer reloads.
fn spawn_reload(inner: Arc<Inner>, mut blocked: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut notices = inner.cluster.map_notices();
        notices.borrow_and_update();
        // The timed reload keeps its own deadline: notices, applied or
        // ignored, do not push it back.
        let mut next = tokio::time::Instant::now() + inner.cluster.config().map_reload;
        while !inner.stop.load(Ordering::Relaxed) {
            let reload = inner.cluster.config().map_reload;
            let listening = !*blocked.borrow();
            tokio::select! {
                _ = blocked.changed() => {}
                _ = tokio::time::sleep_until(next) => {
                    refresh(&inner).await;
                    next = tokio::time::Instant::now() + reload;
                }
                changed = notices.changed(), if listening => {
                    if changed.is_err() {
                        tokio::time::sleep_until(next).await;
                        continue;
                    }
                    refresh(&inner).await;
                }
            }
        }
    })
}

async fn refresh(inner: &Inner) {
    if inner.frozen.load(Ordering::Relaxed) {
        return;
    }
    let fp = crate::store::map_fingerprint(inner.cluster.pool())
        .await
        .ok();
    if let Some(ref fp) = fp {
        if inner.fingerprint.lock().await.as_deref() == Some(fp.as_str()) {
            return;
        }
    }
    if let Ok(mut snap) = load_map(inner.cluster.pool()).await {
        let overrides = inner.overrides.lock().await;
        for (set_id, url) in overrides.iter() {
            if let Some(copies) = snap.copies.get_mut(set_id) {
                for copy in copies.iter_mut() {
                    copy.url = url.clone();
                }
            }
        }
        drop(overrides);
        let node_urls = inner.node_urls.lock().await;
        for copies in snap.copies.values_mut() {
            for copy in copies.iter_mut() {
                if let Some(url) = node_urls.get(&copy.node_id) {
                    copy.url = url.clone();
                }
            }
        }
        drop(node_urls);
        *inner.map.lock().await = snap;
        if let Some(fp) = fp {
            *inner.fingerprint.lock().await = Some(fp);
        }
    }
}

async fn load_map(pool: &sqlx::PgPool) -> anyhow::Result<MapSnap> {
    let sets = sqlx::query_as::<_, (String, String, String, String, i32, i32, String)>(
        "SELECT set_id, pool, namespace, database, copies, ack, lease FROM repl_set",
    )
    .fetch_all(pool)
    .await
    .context("load sets")?;
    let copies = sqlx::query_as::<
        _,
        (
            String,
            String,
            String,
            String,
            String,
            i64,
            String,
            Option<String>,
        ),
    >(
        "SELECT c.set_id, c.node_id, n.url, n.state, c.state, c.applied_lsn,
                COALESCE(c.database, s.database), c.reason
         FROM repl_copy c
         JOIN repl_node n ON n.node_id = c.node_id
         JOIN repl_set s ON s.set_id = c.set_id",
    )
    .fetch_all(pool)
    .await
    .context("load copies")?;
    let layouts = sqlx::query_as::<_, (String, String, i32, i32, Option<i32>, i32, i32)>(
        "SELECT db_id, commit_set, epoch, shard_count, shard_count_next, replica_count, shard_ack
         FROM layout_db",
    )
    .fetch_all(pool)
    .await
    .context("load layouts")?;
    let mut snap = MapSnap::default();
    for (set_id, pool_name, namespace, database, copies_n, ack, lease) in sets {
        snap.sets.insert(
            set_id.clone(),
            SetRow {
                set_id,
                pool: pool_name,
                namespace,
                database,
                copies: copies_n,
                ack,
                lease,
            },
        );
    }
    for (set_id, node_id, url, node_state, state, applied_lsn, database, reason) in copies {
        snap.copies.entry(set_id).or_default().push(CopyRow {
            node_id,
            url,
            node_state,
            state,
            applied_lsn,
            database,
            reason,
        });
    }
    for (db_id, commit_set, epoch, shard_count, shard_count_next, replica_count, shard_ack) in
        layouts
    {
        snap.layouts.insert(
            db_id.clone(),
            LayoutRow {
                db_id,
                commit_set,
                epoch,
                shard_count,
                shard_count_next,
                replica_count,
                shard_ack,
            },
        );
    }
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::time::{Duration, Instant};

    use super::{
        begin_inflight, copy_sample, end_inflight, fail_kind, fail_kind_error, hedge_delay,
        order_loads, p95, pick_pair, reason, remember_sample, shuffle_copies, sorted_ids, Cand,
        FailKind, NodeLoad, LATENCY_SAMPLES,
    };

    fn cand(id: &str) -> Cand {
        Cand {
            node_id: id.to_string(),
        }
    }

    #[test]
    fn statement_error_stays_a_statement() {
        let parse = "There was a problem with the database: Parse error: expected FROM";
        assert_eq!(fail_kind(parse), FailKind::Statement);
        assert!(reason(parse).contains("Parse error"));
        let field = "An error occurred: Found NONE for field title";
        assert_eq!(fail_kind(field), FailKind::Statement);
        assert_eq!(reason(field), field);
    }

    /// scale-audit M14: the engine's reply to a statement on a database that
    /// is not there is SurrealDB 2.7.0's own sentence (probe M14-probe-1.log,
    /// strict mode). The copy switched to another database, so the failure is
    /// the copy's: it is ejected and the read fails over. Through the body is
    /// how the router meets it (`query_json_last`).
    #[test]
    fn a_missing_database_is_a_link_failure() {
        let gone = "The database 'ws_1_0' does not exist";
        assert_eq!(fail_kind(gone), FailKind::Link);
        assert_eq!(reason(gone), "timeout");
        let wrapped = format!("query SELECT text FROM heading: {gone}");
        assert_eq!(fail_kind(&wrapped), FailKind::Link);
        let body = anyhow::Error::from(crate::link::SendError::Body(anyhow::anyhow!(gone)));
        assert_eq!(fail_kind_error(&body), FailKind::Link);
        // Not that sentence: a table the statement names, or a login, is the
        // statement's error on every copy, and no copy is ejected for it.
        for stays in [
            "There was a problem with the database: The table 'heading' does not exist",
            "The database login 'venus_reader' does not exist",
            "The table 'heading' does not exist",
        ] {
            assert_eq!(fail_kind(stays), FailKind::Statement, "{stays}");
            let body = anyhow::Error::from(crate::link::SendError::Body(anyhow::anyhow!(stays)));
            assert_eq!(fail_kind_error(&body), FailKind::Statement, "{stays}");
        }
    }

    #[test]
    fn behind_and_link_stay_separate() {
        let thrown = "An error occurred: behind";
        assert_eq!(fail_kind(thrown), FailKind::Behind);
        assert_eq!(reason(thrown), "behind");
        let refused = "ws 127.0.0.1:1: Connection refused (os error 61)";
        assert_eq!(fail_kind(refused), FailKind::Link);
        assert_eq!(reason(refused), "timeout");
        assert_eq!(fail_kind("ws 127.0.0.1:28731"), FailKind::Link);
        let wrapped = "An error occurred: Connection reset by peer";
        assert_eq!(fail_kind(wrapped), FailKind::Link);
        let searched = "query SELECT text @1@ 'timeout': Parse error: expected FROM";
        assert_eq!(fail_kind(searched), FailKind::Statement);
    }

    #[test]
    fn a_pair_of_two_is_ordered_by_load_then_latency_then_id() {
        let idle = HashMap::new();
        let latency = HashMap::new();
        let both = pick_pair(vec![cand("2"), cand("1")], &idle, &latency, |_| {
            panic!("two copies are already the pair")
        });
        assert_eq!(both, ["1", "2"]);

        let mut busy = HashMap::new();
        busy.insert("1".to_string(), 4);
        let lighter = pick_pair(vec![cand("1"), cand("2")], &busy, &latency, |_| {});
        assert_eq!(lighter, ["2", "1"]);

        let mut p95s = HashMap::new();
        p95s.insert("1".to_string(), Duration::from_millis(30));
        p95s.insert("2".to_string(), Duration::from_millis(5));
        let quicker = pick_pair(vec![cand("1"), cand("2")], &idle, &p95s, |_| {});
        assert_eq!(quicker, ["2", "1"]);
    }

    #[test]
    fn the_pair_is_two_copies_and_the_lowest_id_can_sit_out() {
        let idle = HashMap::new();
        let latency = HashMap::new();
        let picked = pick_pair(
            vec![cand("1"), cand("2"), cand("3")],
            &idle,
            &latency,
            |cands| {
                let n = cands.len();
                cands.swap(0, n - 2);
                cands.swap(1, n - 1);
            },
        );
        assert_eq!(picked, ["2", "3"]);

        let mut busy = HashMap::new();
        busy.insert("2".to_string(), 3);
        let idle_wins = pick_pair(
            vec![cand("1"), cand("2"), cand("3")],
            &busy,
            &latency,
            |cands| {
                let n = cands.len();
                cands.swap(0, n - 2);
                cands.swap(1, n - 1);
            },
        );
        assert_eq!(idle_wins, ["3", "2"]);

        let mut saw_without_lowest = false;
        for _ in 0..200 {
            let picked = pick_pair(
                vec![cand("1"), cand("2"), cand("3")],
                &idle,
                &latency,
                shuffle_copies,
            );
            assert_eq!(picked.len(), 2);
            assert!(picked[0] < picked[1], "{picked:?}");
            if !picked.iter().any(|id| id == "1") {
                saw_without_lowest = true;
            }
        }
        assert!(saw_without_lowest);
    }

    #[test]
    fn a_hedge_counts_as_in_flight_and_times_its_own_send() {
        let mut inflight = HashMap::new();
        begin_inflight(&mut inflight, "2");
        assert_eq!(inflight.get("2").copied(), Some(1));
        end_inflight(&mut inflight, "2");
        assert_eq!(inflight.get("2").copied(), Some(0));
        end_inflight(&mut inflight, "2");
        assert_eq!(inflight.get("2").copied(), Some(0));

        let read = Instant::now();
        let hedge = read + Duration::from_millis(20);
        let done = hedge + Duration::from_millis(5);
        assert_eq!(copy_sample(hedge, done), Duration::from_millis(5));
        assert_eq!(copy_sample(read, done), Duration::from_millis(25));
    }

    #[test]
    fn a_cached_p95_matches_the_window() {
        let mut samples = VecDeque::new();
        let cached = remember_sample(&mut samples, Duration::from_millis(5));
        assert_eq!(cached, p95(Some(&samples)));
        let cached = remember_sample(&mut samples, Duration::from_millis(30));
        assert_eq!(cached, p95(Some(&samples)));
        assert_eq!(cached, Duration::from_millis(30));

        let mut samples = VecDeque::new();
        let mut cached = Duration::ZERO;
        for millis in 0..33 {
            cached = remember_sample(&mut samples, Duration::from_millis(millis));
        }
        assert_eq!(samples.len(), LATENCY_SAMPLES);
        assert_eq!(samples.front().copied(), Some(Duration::from_millis(1)));
        assert_eq!(cached, p95(Some(&samples)));
    }

    #[test]
    fn reserving_a_winner_counts_only_that_copy() {
        let mut loads = HashMap::new();
        loads.insert("1".to_string(), NodeLoad::default());
        loads.insert("2".to_string(), NodeLoad::default());
        let ranked = order_loads(&mut loads, vec![cand("1"), cand("2")], false, |_| {});
        assert_eq!(ranked, ["1", "2"]);
        assert_eq!(loads["1"].inflight, 0);
        assert_eq!(loads["2"].inflight, 0);

        let first = order_loads(&mut loads, vec![cand("1"), cand("2")], true, |_| {});
        assert_eq!(first, ["1", "2"]);
        assert_eq!(loads["1"].inflight, 1);
        assert_eq!(loads["2"].inflight, 0);

        let second = order_loads(&mut loads, vec![cand("1"), cand("2")], true, |_| {});
        assert_eq!(second, ["2", "1"]);
        assert_eq!(loads["1"].inflight, 1);
        assert_eq!(loads["2"].inflight, 1);

        loads.get_mut("1").unwrap().p95 = Duration::from_millis(5);
        loads.get_mut("2").unwrap().p95 = Duration::from_millis(30);
        let quicker = order_loads(&mut loads, vec![cand("2"), cand("1")], true, |_| {});
        assert_eq!(quicker[0], "1");
        assert_eq!(loads["1"].inflight, 2);
        assert_eq!(loads["2"].inflight, 1);
    }

    #[test]
    fn a_missing_p95_uses_the_floor() {
        let floor = Duration::from_millis(20);
        assert_eq!(hedge_delay(Duration::ZERO, floor), floor);
        assert_eq!(hedge_delay(Duration::from_millis(5), floor), floor);
        assert_eq!(
            hedge_delay(Duration::from_millis(40), floor),
            Duration::from_millis(40)
        );
    }

    #[test]
    fn node_ids_are_locked_in_sorted_order() {
        assert_eq!(
            sorted_ids(["b".to_string(), "a".to_string(), "b".to_string()]),
            ["a", "b"]
        );
    }
}

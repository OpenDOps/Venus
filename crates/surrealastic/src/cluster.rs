//! Process-local connections and the map. Postgres is not on the per-entry path.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Context;
use sqlx::PgPool;
use tokio::sync::Mutex;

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
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    /// WebSocket connections opened by this process, all nodes together.
    dials: std::sync::atomic::AtomicU64,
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
    /// The copy rejects the next body (an error that is not a guard reply).
    RejectBodyOnce,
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
}

/// One snapshot into one node. Dropping it frees the build slot.
pub(crate) struct BuildSlot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    cluster: Cluster,
    node: String,
}

impl Drop for BuildSlot {
    fn drop(&mut self) {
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
        let pool = PgPool::connect(database_url)
            .await
            .context("connect postgres")?;
        store::migrate(&pool).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                pool,
                config,
                conns: Mutex::new(HashMap::new()),
                dials: std::sync::atomic::AtomicU64::new(0),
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
        }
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

    /// Test hook: `_repl:state` reads on this node fail until released.
    /// A claim then leaves the copy unseen instead of hanging (recover-5 H5).
    #[cfg(feature = "fault")]
    pub async fn hold_state(&self, node_id: &str, url: &str, hold: bool) -> anyhow::Result<()> {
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
    pub(crate) async fn snapshot_hold_point(&self, stage: SnapshotStage) {
        use std::sync::atomic::Ordering;
        let stage = stage as u8;
        if self.inner.snapshot_stop.load(Ordering::Relaxed) != stage {
            return;
        }
        self.inner.snapshot_stage.store(stage, Ordering::Relaxed);
        self.inner.snapshots_waiting.fetch_add(1, Ordering::Relaxed);
        while self.inner.snapshot_stop.load(Ordering::Relaxed) == stage {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.inner.snapshots_waiting.fetch_sub(1, Ordering::Relaxed);
        self.inner.snapshot_stage.store(0, Ordering::Relaxed);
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

    pub async fn conn(&self, node_id: &str, url: &str) -> anyhow::Result<Arc<Conn>> {
        crate::link::cached(
            &self.inner.conns,
            node_id,
            url,
            &self.inner.config,
            &self.inner.dials,
        )
        .await
    }

    pub async fn disconnect(&self, node_id: &str) {
        self.inner.conns.lock().await.remove(node_id);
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
                   weight = EXCLUDED.weight, state = EXCLUDED.state, state_at = now()",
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
                crate::link::ensure(&conn, &set.namespace, &set.database),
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
        let Some((fence, until)) =
            store::claim_lease(self.pool(), &set.lease, holder, secs).await?
        else {
            return Ok(None);
        };
        let writer = Writer::start(self.clone(), set_id, holder, fence, until, owner).await?;
        Ok(Some(writer))
    }

    pub async fn health(&self, set_id: &str) -> anyhow::Result<Health> {
        let set = store::load_set(self.pool(), set_id).await?;
        let copies = store::load_copies(self.pool(), set_id).await?;
        Ok(store::health_of(&set, &copies))
    }

    pub async fn copies(&self, set_id: &str) -> anyhow::Result<Vec<CopyRow>> {
        store::load_copies(self.pool(), set_id).await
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
}

/// Open a pool, create the layer tables, and close it.
pub async fn migrate(database_url: &str) -> anyhow::Result<()> {
    let pool = PgPool::connect(database_url)
        .await
        .context("connect postgres")?;
    store::migrate(&pool).await
}

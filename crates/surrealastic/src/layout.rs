//! Layout: one commit set, shard sets keyed by an integer, queued apply, refill.
//! No page, doc, or field hash. The caller supplies `key`.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use serde_json::{json, Value};
use tokio::task::{JoinHandle, JoinSet};

use crate::body::Body;
use crate::cluster::Cluster;
use crate::guard::Entry;
use crate::hooks::BoxFut;
use crate::hooks::Owner;
use crate::store::{self, LayoutRow};
use crate::writer::{ShardFix, Writer};

/// One record the caller wants on the shards that `key` lands on.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub key: i64,
    pub item: String,
    pub tag: String,
    pub rids: Vec<String>,
    pub body: Body,
    pub delete: bool,
}

/// A shard a read skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialShard {
    pub shard: i32,
    pub reason: String,
}

/// Rows from the shards that were caught up, and the shards that were not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOut {
    pub rows: String,
    pub partial: Vec<PartialShard>,
}

/// Commit head minus the shard cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardLag {
    pub shard: i32,
    pub behind: i64,
}

struct Pending {
    commit: i64,
    items: Vec<Item>,
}

struct Inner {
    cluster: Cluster,
    writer: Writer,
    db: tokio::sync::Mutex<LayoutRow>,
    owner: Option<Arc<dyn Owner>>,
    queue: tokio::sync::Mutex<BTreeMap<i32, Vec<Pending>>>,
    /// One apply lock per shard index. Live apply and the pump serialize on
    /// that shard only, so a write waiting on shard 1 does not hold shard 0.
    apply: std::sync::Mutex<Vec<Arc<tokio::sync::Mutex<()>>>>,
    /// Last TCP probe. The write path trusts this and does not dial.
    probes: tokio::sync::Mutex<HashMap<String, bool>>,
    /// Shard cursor last applied by this process. A missing shard is unknown.
    cursors: tokio::sync::Mutex<HashMap<i32, i64>>,
    /// Test hook: the pump skips its ticks while this is set.
    pump_held: AtomicBool,
    /// Test hooks: a refill waits after reading `L0` while `refill_held` is set,
    /// and raises `refill_waiting` while it does.
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    refill_held: AtomicBool,
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    refill_waiting: AtomicBool,
    /// TCP probes this process has issued, keyed by node. Fault builds only.
    #[cfg(feature = "fault")]
    tcp_probes: tokio::sync::Mutex<HashMap<String, u64>>,
    /// Each shard set's row and its copies `(node, url)`, loaded at open, so a
    /// read does not query Postgres. Copies move only from step 12 on.
    homes: HashMap<String, (store::SetRow, Vec<(String, String)>)>,
}

/// Longest wait between recovery attempts of one copy that keeps failing.
const RECOVER_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// Wait after the `failures`-th recovery failure in a row: `base`, then
/// doubled each time, capped at `RECOVER_BACKOFF_MAX`.
pub(crate) fn backoff_delay(base: Duration, failures: u32) -> Duration {
    base.saturating_mul(1_u32 << failures.saturating_sub(1).min(16))
        .min(RECOVER_BACKOFF_MAX)
}

pub struct Layout {
    inner: Arc<Inner>,
    stop: Arc<AtomicBool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Layout {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

/// `key % shard_count`, using a non-negative remainder.
pub fn shard_for(key: i64, shard_count: i32) -> i32 {
    key.rem_euclid(shard_count as i64) as i32
}

/// Current shard, and the next layout's shard when that modulus differs.
pub fn shards_for(key: i64, shard_count: i32, shard_count_next: Option<i32>) -> Vec<i32> {
    let mut out = vec![shard_for(key, shard_count)];
    if let Some(next) = shard_count_next {
        let extra = shard_for(key, next);
        if extra != out[0] {
            out.push(extra);
        }
    }
    out
}

pub fn shard_set_id(db_id: &str, epoch: i32, shard: i32) -> String {
    format!("{db_id}:{epoch}:{shard}")
}

/// `{db_id}:{epoch}:{shard}` parsed from the right, so a `db_id` may contain
/// colons. A plain id and a commit id (`{db_id}:commit`) are not this form.
fn shard_set_parts(set_id: &str) -> Option<(&str, i32, i32)> {
    let (rest, shard) = set_id.rsplit_once(':')?;
    let shard: i32 = shard.parse().ok()?;
    if shard < 0 {
        return None;
    }
    let (db_id, epoch) = rest.rsplit_once(':')?;
    if db_id.is_empty() {
        return None;
    }
    let epoch: i32 = epoch.parse().ok()?;
    Some((db_id, epoch, shard))
}

/// The id's epoch is this layout's epoch, and the index sits in `shard_count`
/// or in `shard_count_next` while a resize is open. Both ranges use that epoch.
fn shard_index_matches(
    row_epoch: i32,
    count: i32,
    next: Option<i32>,
    epoch: i32,
    shard: i32,
) -> bool {
    epoch == row_epoch && shard >= 0 && (shard < count || next.is_some_and(|n| shard < n))
}

/// True when `set_id` is a layout shard of some database, not its commit set.
/// A plain id and a commit id return false without reading `layout_db`. A shard
/// id reads that one layout row.
pub async fn is_shard_set(pool: &sqlx::PgPool, set_id: &str) -> anyhow::Result<bool> {
    let Some((db_id, epoch, shard)) = shard_set_parts(set_id) else {
        return Ok(false);
    };
    let row = sqlx::query_as::<_, (i32, i32, Option<i32>)>(
        "SELECT epoch, shard_count, shard_count_next FROM layout_db WHERE db_id = $1",
    )
    .bind(db_id)
    .fetch_optional(pool)
    .await
    .context("layout shard")?;
    let Some((row_epoch, count, next)) = row else {
        return Ok(false);
    };
    Ok(shard_index_matches(row_epoch, count, next, epoch, shard))
}

/// True when `set_id` is some database's commit set (`{db_id}:commit`).
/// Any other id returns false without reading `layout_db`.
pub async fn is_commit_set(pool: &sqlx::PgPool, set_id: &str) -> anyhow::Result<bool> {
    if !set_id.ends_with(":commit") {
        return Ok(false);
    }
    let found: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM layout_db WHERE commit_set = $1 LIMIT 1")
            .bind(set_id)
            .fetch_optional(pool)
            .await
            .context("commit set")?;
    Ok(found.is_some())
}

/// First commit lsn a refill may read from the log. Never `L0` or below.
pub fn log_tail_start(l0: i64) -> i64 {
    l0 + 1
}

/// Split items into entries of at most `max_docs` and `max_bytes`.
pub fn pack_items(items: &[Item], max_docs: u32, max_bytes: u32) -> Vec<Vec<Item>> {
    let mut packs = Vec::new();
    let mut current = Vec::new();
    let mut bytes = 0_u32;
    for item in items {
        let size = item_bytes(item);
        let full = !current.is_empty()
            && (current.len() as u32 >= max_docs || bytes.saturating_add(size) > max_bytes);
        if full {
            packs.push(std::mem::take(&mut current));
            bytes = 0;
        }
        bytes = bytes.saturating_add(size);
        current.push(item.clone());
    }
    if !current.is_empty() {
        packs.push(current);
    }
    packs
}

fn item_bytes(item: &Item) -> u32 {
    let n = if item.delete {
        item.rids.iter().map(|rid| rid.len() + 8).sum()
    } else {
        item.body.logged().to_string().len()
    };
    n as u32
}

const ITEM_DDL: &str = r#"
DEFINE TABLE IF NOT EXISTS _layout_item SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS item ON _layout_item TYPE string;
DEFINE FIELD IF NOT EXISTS tag ON _layout_item TYPE string;
DEFINE FIELD IF NOT EXISTS rids ON _layout_item TYPE array<string>;
DEFINE FIELD IF NOT EXISTS body ON _layout_item FLEXIBLE TYPE object;
DEFINE FIELD IF NOT EXISTS commit ON _layout_item TYPE int;
DEFINE TABLE IF NOT EXISTS _layout_commit SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS items ON _layout_commit FLEXIBLE TYPE array;
"#;

/// `_layout_rids:{key}` holds the record ids this shard last wrote for that item,
/// so the next version can delete the ones it no longer writes.
const CURSOR_DDL: &str = r#"
DEFINE TABLE IF NOT EXISTS _layout SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS commit ON _layout TYPE int;
DEFINE TABLE IF NOT EXISTS _layout_rids SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS rids ON _layout_rids TYPE array<string>;
"#;

/// Layout DDL for a commit set (`true`) or a shard (`false`).
pub(crate) fn layout_ddl(commit_set: bool) -> &'static str {
    if commit_set {
        ITEM_DDL
    } else {
        CURSOR_DDL
    }
}

/// Layout DDL plus the owner's `schema(set)` statements. `ensure_one` and a
/// catch-up that replays a wiped copy from 1 both apply this.
pub(crate) async fn schema_for(
    set_id: &str,
    commit_set: bool,
    owner: Option<&Arc<dyn Owner>>,
) -> anyhow::Result<Vec<String>> {
    let mut statements = vec![layout_ddl(commit_set).trim().to_string()];
    if let Some(owner) = owner {
        statements.extend(owner.schema(set_id).await?);
    }
    Ok(statements)
}

pub(crate) fn join_schema(statements: &[String]) -> String {
    let mut extra = String::new();
    for statement in statements {
        extra.push_str(statement);
        if !statement.trim_end().ends_with(';') {
            extra.push(';');
        }
        extra.push('\n');
    }
    extra
}

impl Layout {
    /// Claim the commit set, attach its shard sets, and apply each copy's schema.
    pub async fn open(
        cluster: Cluster,
        db_id: &str,
        holder: &str,
        owner: Option<Arc<dyn Owner>>,
    ) -> anyhow::Result<Self> {
        let row = store::load_layout(cluster.pool(), db_id).await?;
        // Lease first: a process that does not hold it writes nothing, not
        // even idempotent DDL. The writer reads each copy's position before
        // `ensure`; a database that does not exist yet reads as 0.
        let mut writer = cluster
            .claim(&row.commit_set, holder)
            .await?
            .context("commit set lease is held")?;
        if let Some(owner) = owner.as_ref() {
            writer.set_owner(Arc::clone(owner));
        }
        let schemas = ensure_schema(&cluster, &row, owner.as_ref()).await?;
        let mut homes = HashMap::new();
        for shard in 0..span(&row) {
            let set_id = shard_set_id(&row.db_id, row.epoch, shard);
            writer.attach(&set_id).await?;
            let set = store::load_set(cluster.pool(), &set_id).await?;
            let copies = cluster
                .copies(&set_id)
                .await?
                .into_iter()
                .map(|copy| (copy.node_id, copy.url))
                .collect();
            homes.insert(set_id, (set, copies));
        }
        for (set_id, schema) in schemas {
            writer.set_schema(&set_id, schema).await;
        }
        let apply_slots = span(&row).max(1) as usize;
        let inner = Arc::new(Inner {
            cluster,
            writer,
            db: tokio::sync::Mutex::new(row),
            owner,
            queue: tokio::sync::Mutex::new(BTreeMap::new()),
            apply: std::sync::Mutex::new(
                (0..apply_slots)
                    .map(|_| Arc::new(tokio::sync::Mutex::new(())))
                    .collect(),
            ),
            probes: tokio::sync::Mutex::new(HashMap::new()),
            cursors: tokio::sync::Mutex::new(HashMap::new()),
            pump_held: AtomicBool::new(false),
            refill_held: AtomicBool::new(false),
            refill_waiting: AtomicBool::new(false),
            #[cfg(feature = "fault")]
            tcp_probes: tokio::sync::Mutex::new(HashMap::new()),
            homes,
        });
        let fix: Arc<dyn crate::writer::ShardFix> = inner.clone();
        inner.writer.set_shard_fix(Arc::downgrade(&fix));
        drop(fix);
        rebuild_queue(&inner).await?;
        let stop = Arc::new(AtomicBool::new(false));
        let pump = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if inner.pump_held.load(Ordering::Relaxed) {
                        continue;
                    }
                    let shards: Vec<i32> = inner.queue.lock().await.keys().copied().collect();
                    for shard in shards {
                        if inner.apply_queued(shard).await.is_err() {
                            continue;
                        }
                    }
                }
            })
        };
        let probe = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    tokio::time::sleep(inner.cluster.config().probe).await;
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    inner.probe_all().await;
                }
            })
        };
        Ok(Self {
            inner,
            stop,
            tasks: vec![pump, probe],
        })
    }

    /// Commit, then apply. The number returned is the last commit lsn.
    /// A job that fits in one entry stays one entry. A larger job is several
    /// entries, each within the entry limits, and the shards apply once.
    pub async fn write(&self, commit_body: Body, items: Vec<Item>) -> anyhow::Result<i64> {
        let docs = self.inner.cluster.config().entry_docs;
        let bytes = self.inner.cluster.config().entry_bytes;
        let chunks = commit_chunks(commit_body, &items, docs, bytes)?;
        let tag = entry_tag(&items);
        let commit_set = self.db().await.commit_set;
        let mut last = 0_i64;
        for (body, _) in chunks {
            last = match self.inner.writer.write(&commit_set, body, &tag).await {
                Ok(lsn) => lsn,
                Err(err) => return Err(commit_error(err)),
            };
        }
        let inner = Arc::clone(&self.inner);
        inner.fan_out(last, &items).await;
        Ok(last)
    }

    pub async fn read(&self, query: &str, min_commit: Option<i64>) -> anyhow::Result<ReadOut> {
        accept_read(query)?;
        let db = self.db().await;
        let mut rows = String::new();
        let mut partial = Vec::new();
        for shard in 0..db.shard_count {
            match self.inner.read_shard(shard, query, min_commit).await {
                Ok(text) => {
                    rows.push_str(&text);
                    rows.push('\n');
                }
                Err(reason) => partial.push(PartialShard { shard, reason }),
            }
        }
        Ok(ReadOut { rows, partial })
    }

    pub async fn lag(&self) -> anyhow::Result<Vec<ShardLag>> {
        let db = self.db().await;
        let head = self.inner.writer.head(&db.commit_set).await;
        let mut out = Vec::new();
        for shard in 0..span(&db) {
            let cursor = self.inner.cursor(shard).await.unwrap_or(0);
            out.push(ShardLag {
                shard,
                behind: head.saturating_sub(cursor),
            });
        }
        Ok(out)
    }

    /// Commit head minus the cursors this process has applied.
    /// A shard with no remembered cursor is omitted, so a missed probe is not behind.
    pub async fn cached_lag(&self) -> Vec<ShardLag> {
        let db = self.db().await;
        let head = self.inner.writer.head(&db.commit_set).await;
        let cursors = self.inner.cursors.lock().await;
        (0..span(&db))
            .filter_map(|shard| {
                let cursor = cursors.get(&shard).copied()?;
                Some(ShardLag {
                    shard,
                    behind: head.saturating_sub(cursor),
                })
            })
            .collect()
    }

    /// One guarded entry of `DEFINE` / `REMOVE` statements on `set_id`.
    pub async fn define_on(&self, set_id: &str, statements: &[String]) -> anyhow::Result<i64> {
        let mut body = Body::new();
        for statement in statements {
            body = body.define(statement)?;
        }
        let shard = {
            let db = self.inner.db.lock().await.clone();
            (0..span(&db)).find(|&shard| shard_set_id(&db.db_id, db.epoch, shard) == set_id)
        };
        let apply = shard.map(|shard| self.inner.shard_apply(shard));
        let _guard = match apply.as_ref() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        self.inner.ready(set_id).await?;
        self.inner.writer.write(set_id, body, "define").await
    }

    /// Replay this process's entries onto copies that missed them.
    /// A copy stays `lagging` until replay reaches the head.
    /// An explicit request tries now, even for a copy the probe timer is
    /// backing off from, and waits for those jobs.
    pub async fn catch_up(&self, set_id: &str) -> anyhow::Result<()> {
        self.inner.refresh_probes_for(set_id).await;
        let nodes = self.inner.writer.copy_nodes(set_id).await;
        let mut first = None;
        for node in nodes {
            let ready = self.inner.probes.lock().await.get(&node).copied() != Some(false);
            if !ready {
                self.inner.mark_down(set_id, &node).await;
                continue;
            }
            let state = self.inner.writer.copy_state(set_id, &node).await;
            if state.as_deref() == Some("in_sync") {
                continue;
            }
            if matches!(state.as_deref(), Some("refused") | Some("failed")) {
                continue;
            }
            if let Err(err) = self.inner.writer.catch_up_copy(set_id, &node, None).await {
                first.get_or_insert(err);
            }
        }
        match first {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Test hook: the next refill stops right after it reads `L0` until released.
    #[cfg(feature = "fault")]
    pub fn hold_refill(&self, held: bool) {
        self.inner.refill_held.store(held, Ordering::Relaxed);
    }

    /// Test hook: a refill is waiting after reading `L0`.
    #[cfg(feature = "fault")]
    pub fn refill_waiting(&self) -> bool {
        self.inner.refill_waiting.load(Ordering::Relaxed)
    }

    /// Test hook: stop the background pump from applying queued commits.
    /// Writes and explicit catch-up still run.
    #[cfg(feature = "fault")]
    pub fn hold_pump(&self, held: bool) {
        self.inner.pump_held.store(held, Ordering::Relaxed);
    }

    /// Most entries ever in flight at once to one copy, lane and catch-up together.
    #[cfg(feature = "fault")]
    pub async fn peak_in_flight(&self, set_id: &str, node: &str) -> u32 {
        self.inner.writer.peak_in_flight(set_id, node).await
    }

    /// Whether holding shard `a`'s apply lock also blocks shard `b`.
    /// Distinct shards must not share a mutex.
    #[cfg(feature = "fault")]
    pub async fn apply_lock_blocks(&self, a: i32, b: i32) -> bool {
        let left = self.inner.shard_apply(a);
        let right = self.inner.shard_apply(b);
        let _held = left.lock().await;
        let blocked = right.try_lock().is_err();
        blocked
    }

    /// Test hook: hold this shard's apply lock until the guard is dropped.
    #[cfg(feature = "fault")]
    pub async fn lock_apply(&self, shard: i32) -> tokio::sync::OwnedMutexGuard<()> {
        self.inner.shard_apply(shard).lock_owned().await
    }

    /// Test hook: run one probe tick now (nodes concurrently, then each set).
    #[cfg(feature = "fault")]
    pub async fn probe_now(&self) {
        self.inner.probe_all().await;
    }

    /// Test hook: TCP probes issued per node id.
    #[cfg(feature = "fault")]
    pub async fn tcp_probes(&self) -> HashMap<String, u64> {
        self.inner.tcp_probes.lock().await.clone()
    }

    /// Test hook: a catch-up job is on this copy's lane.
    #[cfg(feature = "fault")]
    pub async fn is_catching(&self, set_id: &str, node: &str) -> bool {
        self.inner.writer.is_catching(set_id, node).await
    }

    /// Test hook: the probe is skipping this copy after a failed catch-up.
    #[cfg(feature = "fault")]
    pub async fn in_backoff(&self, set_id: &str, node: &str) -> bool {
        self.inner.writer.in_backoff(set_id, node).await
    }

    /// Replay sends refused with an error that is not a guard reply, so far.
    #[cfg(feature = "fault")]
    pub fn rejected_replays(&self) -> u64 {
        self.inner.writer.rejected_replays()
    }

    /// `(from, to)` of each `_repl_log` range read the last catch-up job made for `set_id`.
    #[cfg(feature = "fault")]
    pub async fn catch_up_reads(&self, set_id: &str) -> Vec<(i64, i64)> {
        self.inner.writer.catch_up_reads(set_id).await
    }

    /// Commits still queued for `shard`, in the order they will apply.
    #[cfg(feature = "fault")]
    pub async fn queued(&self, shard: i32) -> Vec<i64> {
        self.inner
            .queue
            .lock()
            .await
            .get(&shard)
            .map(|list| list.iter().map(|p| p.commit).collect())
            .unwrap_or_default()
    }

    /// Fill an empty shard from the commit set's item table. A sibling shard is not a source.
    pub async fn refill(&self, shard: i32) -> anyhow::Result<()> {
        self.inner.refill(shard).await
    }

    /// Trim the commit set. Shard cursors do not hold the log open.
    pub async fn retain(&self) -> anyhow::Result<()> {
        let commit = self.db().await.commit_set;
        self.inner.writer.retain(&commit).await
    }

    async fn db(&self) -> LayoutRow {
        self.inner.db.lock().await.clone()
    }
}

impl Inner {
    fn shard_apply(&self, shard: i32) -> Arc<tokio::sync::Mutex<()>> {
        let mut slots = self.apply.lock().unwrap_or_else(|err| err.into_inner());
        let idx = shard as usize;
        while slots.len() <= idx {
            slots.push(Arc::new(tokio::sync::Mutex::new(())));
        }
        Arc::clone(&slots[idx])
    }

    async fn fan_out(self: &Arc<Self>, commit: i64, items: &[Item]) {
        let db = self.db.lock().await.clone();
        let grouped = group_items(items, db.shard_count, db.shard_count_next);
        let mut jobs = Vec::new();
        for shard in 0..span(&db) {
            let set_id = shard_set_id(&db.db_id, db.epoch, shard);
            self.note_health(&set_id, false).await;
            let group = grouped.get(&shard).cloned().unwrap_or_default();
            jobs.push((shard, group));
        }
        let mut set = JoinSet::new();
        for (shard, group) in jobs {
            let inner = Arc::clone(self);
            set.spawn(async move { inner.apply_in_order(shard, commit, &group).await });
        }
        while set.join_next().await.is_some() {}
    }

    /// Pump tick for one shard: apply what is queued, in commit order.
    /// `try_lock` so a write waiting on this shard does not stall the pump
    /// for every other shard.
    async fn apply_queued(&self, shard: i32) -> anyhow::Result<()> {
        if !self.queue.lock().await.contains_key(&shard) {
            return Ok(());
        }
        let lock = self.shard_apply(shard);
        let Ok(_guard) = lock.try_lock() else {
            return Ok(());
        };
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        self.note_health(&set_id, false).await;
        // A copy that is still down leaves the rest queued for the next tick.
        let _ = self.drain_queue(shard).await;
        Ok(())
    }

    /// A new commit goes after every commit already queued for this shard.
    /// A copy revived between pump ticks must not see commit n+1 before n.
    /// This shard's apply lock is held so the pump cannot drain in between.
    async fn apply_in_order(&self, shard: i32, commit: i64, items: &[Item]) -> anyhow::Result<()> {
        let lock = self.shard_apply(shard);
        let _guard = lock.lock().await;
        let result = async {
            self.drain_queue(shard).await?;
            self.apply_group(shard, commit, items).await
        }
        .await;
        if result.is_err() {
            self.queue
                .lock()
                .await
                .entry(shard)
                .or_default()
                .push(Pending {
                    commit,
                    items: items.to_vec(),
                });
        }
        result
    }

    /// Apply this shard's queued commits oldest first, removing each once it
    /// lands. Stops at the first one that cannot apply. Caller holds this
    /// shard's apply lock.
    async fn drain_queue(&self, shard: i32) -> anyhow::Result<()> {
        // The commit log no longer holds what this cursor needs. Drop the
        // queue and refill from `_layout_item` instead of replaying from 1.
        if self.trimmed_behind(shard).await? {
            self.refill_trimmed(shard).await?;
            self.queue.lock().await.remove(&shard);
            return Ok(());
        }
        loop {
            let next = {
                let queue = self.queue.lock().await;
                queue.get(&shard).and_then(|v| v.first()).map(|p| Pending {
                    commit: p.commit,
                    items: p.items.clone(),
                })
            };
            let Some(pending) = next else {
                return Ok(());
            };
            self.apply_group(shard, pending.commit, &pending.items)
                .await?;
            let mut queue = self.queue.lock().await;
            if let Some(list) = queue.get_mut(&shard) {
                if list.first().map(|p| p.commit) == Some(pending.commit) {
                    list.remove(0);
                }
                if list.is_empty() {
                    queue.remove(&shard);
                }
            }
        }
    }

    async fn apply_group(&self, shard: i32, commit: i64, items: &[Item]) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        if !self.writer.has_in_sync(&set_id).await {
            anyhow::bail!("no in-sync copy");
        }
        let docs = self.cluster.config().entry_docs;
        let bytes = self.cluster.config().entry_bytes;
        let packed = pack_items(items, docs, bytes);
        let packs = if packed.is_empty() {
            vec![Vec::new()]
        } else {
            packed
        };
        for (index, pack) in packs.iter().enumerate() {
            let last = index + 1 == packs.len();
            let body = shard_body(pack, commit, last)?;
            let tag = entry_tag(pack);
            self.writer.write(&set_id, body, &tag).await?;
        }
        self.note_cursor(shard, commit).await;
        Ok(())
    }

    async fn note_cursor(&self, shard: i32, commit: i64) {
        let mut cursors = self.cursors.lock().await;
        let slot = cursors.entry(shard).or_insert(0);
        if commit > *slot {
            *slot = commit;
        }
    }

    async fn ready(&self, set_id: &str) -> anyhow::Result<bool> {
        self.note_health(set_id, false).await;
        Ok(self.writer.has_in_sync(set_id).await)
    }

    /// A healthy socket stays up. TCP runs only on the probe timer and an
    /// explicit catch-up. A write uses the last answer and does not dial.
    async fn note_health(&self, set_id: &str, probe: bool) {
        if probe {
            return;
        }
        // Write path: memory only. No dial, no reconnect, no Postgres read.
        // A copy the last probe found down leaves the live stream here. A
        // copy that is only behind is caught up by the probe, not by a write.
        for node in self.writer.copy_nodes(set_id).await {
            let down = self.probes.lock().await.get(&node).copied() == Some(false);
            let lagging = self.writer.copy_state(set_id, &node).await.as_deref() == Some("lagging");
            if down && !lagging {
                self.mark_down(set_id, &node).await;
            }
        }
    }

    /// TCP-probe each node in `urls` concurrently and store the result.
    async fn probe_urls(&self, urls: HashMap<String, String>) {
        #[cfg(feature = "fault")]
        {
            let mut counts = self.tcp_probes.lock().await;
            for node in urls.keys() {
                *counts.entry(node.clone()).or_insert(0) += 1;
            }
        }
        let mut set = JoinSet::new();
        for (node, url) in urls {
            set.spawn(async move { (node, node_ready(&url).await) });
        }
        while let Some(joined) = set.join_next().await {
            let Ok((node, ready)) = joined else {
                continue;
            };
            self.probes.lock().await.insert(node, ready);
        }
    }

    async fn all_copy_urls(&self) -> HashMap<String, String> {
        let db = self.db.lock().await.clone();
        let mut urls = HashMap::new();
        let mut sets = vec![db.commit_set.clone()];
        for shard in 0..span(&db) {
            sets.push(shard_set_id(&db.db_id, db.epoch, shard));
        }
        for set_id in sets {
            for (node, url) in self.writer.copy_urls(&set_id).await {
                urls.entry(node).or_insert(url);
            }
        }
        urls
    }

    async fn refresh_probes_for(&self, set_id: &str) {
        let urls: HashMap<_, _> = self.writer.copy_urls(set_id).await.into_iter().collect();
        self.probe_urls(urls).await;
    }

    /// Recover copies of `set_id` that the last node probe found up and that
    /// are not at the head. No TCP, no Postgres. Catch-up is queued on the
    /// lane and not awaited; `finish` records backoff.
    async fn probe_set(&self, set_id: &str) {
        if let Some((_, _, shard)) = shard_set_parts(set_id) {
            if self.trimmed_behind(shard).await.unwrap_or(false) {
                if let Err(err) = self.refill_trimmed(shard).await {
                    eprintln!("surrealastic: refill trimmed {set_id}: {err:#}");
                } else {
                    self.queue.lock().await.remove(&shard);
                }
                return;
            }
        }
        let copies = self.writer.copy_urls(set_id).await;
        for (node, _) in copies {
            let ready = self.probes.lock().await.get(&node).copied() == Some(true);
            if !ready {
                self.mark_down(set_id, &node).await;
                continue;
            }
            // An in-sync copy that is behind answers the next live entry with
            // `gap`, which starts its catch-up. The probe brings back the copies
            // that left the live stream.
            let state = self.writer.copy_state(set_id, &node).await;
            if state.as_deref() == Some("in_sync") {
                continue;
            }
            // A copy that rejected a body another copy committed is repaired
            // (recover.md steps 6 and 7), not retried on the timer.
            if matches!(state.as_deref(), Some("refused") | Some("failed")) {
                continue;
            }
            if self.writer.is_catching(set_id, &node).await {
                continue;
            }
            if self.writer.in_backoff(set_id, &node).await {
                continue;
            }
            // Its tip may be ahead of the head this claim could see (H5).
            // Catch-up to that lower head would mark the tip in sync and the
            // next entry would reuse its lsn.
            if self.writer.is_unseen(set_id, &node).await {
                continue;
            }
            // Starting every lagging copy at once would leave the later ones
            // with no source (`start` skips catching copies). The next tick
            // starts them once this job is no longer catching.
            if !self.writer.has_catch_up_source(set_id, &node).await {
                continue;
            }
            let _ = self.writer.start_catch_up(set_id, &node).await;
        }
    }

    async fn mark_down(&self, set_id: &str, node: &str) {
        self.cluster.disconnect(node).await;
        if self.writer.copy_state(set_id, node).await.as_deref() != Some("lagging") {
            let _ = self.writer.force_lagging(set_id, node).await;
        }
    }

    /// One tick: probe each node once, concurrently, then recover each set
    /// from that result with no further network work.
    async fn probe_all(&self) {
        self.probe_urls(self.all_copy_urls().await).await;
        let db = self.db.lock().await.clone();
        self.probe_set(&db.commit_set).await;
        for shard in 0..span(&db) {
            let set_id = shard_set_id(&db.db_id, db.epoch, shard);
            self.probe_set(&set_id).await;
        }
    }

    async fn read_shard(
        &self,
        shard: i32,
        query: &str,
        min_commit: Option<i64>,
    ) -> Result<String, String> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        // Homes come from memory, loaded at open. A read does not touch Postgres
        // or open a TCP probe.
        let Some((set, homes)) = self.homes.get(&set_id) else {
            return Err(format!("unknown set {set_id}"));
        };
        let script = match min_commit {
            Some(min) => format!(
                "LET $n = (SELECT VALUE commit FROM ONLY _layout:cursor) ?? 0; IF type::int($n) < {min} {{ THROW \"behind\"; }}; {query}"
            ),
            None => query.to_string(),
        };
        let wait = self.cluster.config().shard_timeout;
        // No in-sync copy reads as `behind`; an in-sync copy that does not
        // answer within the shard timeout reads as `timeout` and fails over.
        let mut why = "behind".to_string();
        for (node, url) in homes {
            if self.writer.copy_state(&set_id, node).await.as_deref() != Some("in_sync") {
                continue;
            }
            let read = async {
                let conn = self.cluster.conn(node, url).await?;
                crate::link::query_json(&conn, &set.namespace, &set.database, &script).await
            };
            match tokio::time::timeout(wait, read).await {
                Ok(Ok(value)) => {
                    return Ok(match value {
                        Value::String(text) => text,
                        other => other.to_string(),
                    });
                }
                Ok(Err(err)) if crate::writer::transport(&err) => {
                    why = "timeout".to_string();
                }
                Ok(Err(err)) if err.to_string().contains("behind") => {
                    why = "behind".to_string();
                }
                // The database rejected the statement: every copy would.
                Ok(Err(err)) => return Err(format!("{err:#}")),
                Err(_) => {
                    why = "timeout".to_string();
                }
            }
        }
        Err(why)
    }

    async fn cursor(&self, shard: i32) -> anyhow::Result<i64> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let copies = self.cluster.copies(&set_id).await?;
        let set = store::load_set(self.cluster.pool(), &set_id).await?;
        let mut best = 0_i64;
        for copy in copies {
            if !node_ready(&copy.url).await {
                continue;
            }
            for attempt in 0..2 {
                let Ok(conn) = self.cluster.conn(&copy.node_id, &copy.url).await else {
                    break;
                };
                match crate::link::query_json(
                    &conn,
                    &set.namespace,
                    &set.database,
                    "SELECT commit FROM _layout:cursor;",
                )
                .await
                {
                    Ok(value) => {
                        if let Some(n) = json_i64(&value, "commit") {
                            best = best.max(n);
                        }
                        break;
                    }
                    Err(_) if attempt == 0 => self.cluster.disconnect(&copy.node_id).await,
                    Err(_) => break,
                }
            }
        }
        Ok(best)
    }

    /// Cursor from a copy that answered. `None` when every copy is down, so a
    /// stopped shard is not treated as cursor 0.
    async fn cursor_answered(&self, shard: i32) -> anyhow::Result<Option<i64>> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let copies = self.cluster.copies(&set_id).await?;
        let set = store::load_set(self.cluster.pool(), &set_id).await?;
        let mut best: Option<i64> = None;
        for copy in copies {
            if !node_ready(&copy.url).await {
                continue;
            }
            let Ok(Ok(conn)) =
                tokio::time::timeout(PROBE_DIAL, self.cluster.conn(&copy.node_id, &copy.url)).await
            else {
                continue;
            };
            let value = match tokio::time::timeout(
                PROBE_DIAL,
                crate::link::query_json(
                    &conn,
                    &set.namespace,
                    &set.database,
                    "SELECT commit FROM _layout:cursor;",
                ),
            )
            .await
            {
                Ok(Ok(value)) => value,
                // A cancelled read must not leave the cached socket mid-query.
                _ => {
                    self.cluster.disconnect(&copy.node_id).await;
                    continue;
                }
            };
            let n = json_i64(&value, "commit").unwrap_or(0);
            best = Some(best.unwrap_or(0).max(n));
        }
        Ok(best)
    }

    /// This shard's next commit is not in the retained log.
    /// A writer that has not trimmed does no I/O here: probing a paused copy
    /// to discover that the log still starts at 1 must not touch its socket.
    async fn trimmed_behind(&self, shard: i32) -> anyhow::Result<bool> {
        let db = self.db.lock().await.clone();
        let trimmed = self.writer.trimmed_to(&db.commit_set).await;
        if trimmed <= 0 {
            return Ok(false);
        }
        let head = self.writer.head(&db.commit_set).await;
        let Some(cursor) = self.cursor_answered(shard).await? else {
            return Ok(false);
        };
        Ok(cursor < head && cursor < trimmed)
    }

    /// Oldest remaining commit lsn. Memory from this writer's retain, otherwise
    /// the first `_repl_log` row still on an answering copy.
    async fn oldest_commit(&self, commit_set: &str) -> anyhow::Result<CommitLog> {
        let head = self.writer.head(commit_set).await;
        let trimmed = self.writer.trimmed_to(commit_set).await;
        if trimmed > 0 {
            if trimmed >= head {
                return Ok(CommitLog::Empty);
            }
            return Ok(CommitLog::At(trimmed + 1));
        }
        let set = store::load_set(self.cluster.pool(), commit_set).await?;
        let copies = self.cluster.copies(commit_set).await?;
        let mut saw = false;
        for copy in copies {
            if !node_ready(&copy.url).await {
                continue;
            }
            let Ok(Ok(conn)) =
                tokio::time::timeout(PROBE_DIAL, self.cluster.conn(&copy.node_id, &copy.url)).await
            else {
                continue;
            };
            let value = match tokio::time::timeout(
                PROBE_DIAL,
                crate::link::query_json(
                    &conn,
                    &set.namespace,
                    &set.database,
                    "SELECT VALUE id FROM _repl_log ORDER BY id LIMIT 1;",
                ),
            )
            .await
            {
                Ok(Ok(value)) => value,
                _ => {
                    self.cluster.disconnect(&copy.node_id).await;
                    continue;
                }
            };
            if value.is_null() || value.as_array().is_some_and(|rows| rows.is_empty()) {
                saw = true;
                continue;
            }
            if let Some(lsn) = log_id(&value) {
                return Ok(CommitLog::At(lsn));
            }
        }
        if saw {
            Ok(CommitLog::Empty)
        } else {
            Ok(CommitLog::Unread)
        }
    }

    /// A previous process trimmed this commit set. This writer has no memory of
    /// that, so the open reads the log once. Paused copies are not dialed.
    async fn inherited_trim(&self, shard: i32) -> anyhow::Result<bool> {
        let db = self.db.lock().await.clone();
        if self.writer.trimmed_to(&db.commit_set).await > 0 {
            return Ok(false);
        }
        let head = self.writer.head(&db.commit_set).await;
        if head <= 0 {
            return Ok(false);
        }
        let Some(cursor) = self.cursor_answered(shard).await? else {
            return Ok(false);
        };
        if cursor >= head {
            return Ok(false);
        }
        match self.oldest_commit(&db.commit_set).await? {
            CommitLog::Unread => Ok(false),
            CommitLog::Empty => Ok(true),
            CommitLog::At(oldest) => Ok(cursor + 1 < oldest),
        }
    }

    /// Empty every copy that answers and fill it from `_layout_item`.
    /// The in-memory queue is the caller's to drop. The owner is not called.
    async fn refill_trimmed(&self, shard: i32) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let copies = self.cluster.copies(&set_id).await?;
        let mut live = Vec::new();
        for copy in &copies {
            if node_ready(&copy.url).await {
                live.push(copy.node_id.clone());
            }
        }
        if live.is_empty() {
            anyhow::bail!("no copy to refill");
        }
        for node in &live {
            self.writer.set_catching(&set_id, node, true).await;
        }
        let mut failed: Option<anyhow::Error> = None;
        for node in &live {
            if let Err(err) = self.refill_one(&set_id, node).await {
                failed = Some(err);
                break;
            }
        }
        if let Some(err) = failed {
            for node in &live {
                self.writer.set_catching(&set_id, node, false).await;
            }
            return Err(err);
        }
        Ok(())
    }

    async fn refill(&self, shard: i32) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let commit = store::load_set(self.cluster.pool(), &db.commit_set).await?;
        let l0 = commit_head(&self.cluster, &commit).await?;
        #[cfg(feature = "fault")]
        {
            while self.refill_held.load(Ordering::Relaxed) {
                self.refill_waiting.store(true, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            self.refill_waiting.store(false, Ordering::Relaxed);
        }
        // The tail, when there is one, starts at L0 + 1. The item table is the source.
        let _tail = log_tail_start(l0);
        ensure_one(&self.cluster, &set_id, false, self.owner.as_ref()).await?;
        refuse_filled(&self.cluster, &set_id).await?;
        self.writer.reset_progress(&set_id).await;
        for copy in self.cluster.copies(&set_id).await? {
            self.writer.revive(&set_id, &copy.node_id).await?;
        }
        let stored = read_item_table(&self.cluster, &commit).await?;
        let mut items = Vec::new();
        for row in stored {
            if shards_for(row.key, db.shard_count, db.shard_count_next).contains(&shard) {
                items.push(row.into_item());
            }
        }
        let docs = self.cluster.config().entry_docs;
        let bytes = self.cluster.config().entry_bytes;
        let packs = if items.is_empty() {
            vec![Vec::new()]
        } else {
            pack_items(&items, docs, bytes)
        };
        for (index, pack) in packs.iter().enumerate() {
            let last = index + 1 == packs.len();
            let body = shard_body(pack, l0, last)?;
            self.writer.write(&set_id, body, "refill").await?;
        }
        self.note_cursor(shard, l0).await;
        let head = self.writer.head(&db.commit_set).await;
        if head > l0 {
            let later = read_commits(&self.cluster, &commit, log_tail_start(l0), head).await?;
            for (commit_lsn, committed) in later {
                let group: Vec<Item> = committed
                    .into_iter()
                    .filter(|item| {
                        shards_for(item.key, db.shard_count, db.shard_count_next).contains(&shard)
                    })
                    .collect();
                self.apply_group(shard, commit_lsn, &group).await?;
            }
        }
        Ok(())
    }

    /// One shard copy. Emptied, then filled from `_layout_item` and
    /// `_layout_commit`. Its other copy's `_repl_log` is not read, and that
    /// copy's `applied_lsn` is not moved.
    async fn refill_one(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        let Some((db_id, _, shard)) = shard_set_parts(set_id) else {
            anyhow::bail!("{set_id} is not a shard");
        };
        if db_id != db.db_id {
            anyhow::bail!("{set_id} is another layout");
        }
        let commit = store::load_set(self.cluster.pool(), &db.commit_set).await?;
        let l0 = commit_head(&self.cluster, &commit).await?;
        let set = store::load_set(self.cluster.pool(), set_id).await?;
        let copies = self.cluster.copies(set_id).await?;
        let target = copies
            .iter()
            .find(|copy| copy.node_id == node)
            .context("shard copy")?;
        let conn = self.cluster.conn(&target.node_id, &target.url).await?;
        let ns = crate::guard::quote_ident(&set.namespace);
        let database = crate::guard::quote_ident(&set.database);
        crate::link::exec(
            &conn,
            &format!(
                "USE NS {ns}; REMOVE DATABASE IF EXISTS {database}; DEFINE DATABASE {database};"
            ),
        )
        .await
        .context("refill empty")?;
        self.cluster.note_refill();
        crate::link::ensure(&conn, &set.namespace, &set.database).await?;
        let schema = self.writer.schema_of(set_id).await;
        let extra = join_schema(&schema);
        if !extra.trim().is_empty() {
            crate::link::raw(&conn, &set.namespace, &set.database, &extra)
                .await
                .context("refill schema")?;
        }
        let stored = read_item_table(&self.cluster, &commit).await?;
        let mut items = Vec::new();
        for row in stored {
            if shards_for(row.key, db.shard_count, db.shard_count_next).contains(&shard) {
                items.push(row.into_item());
            }
        }
        let docs = self.cluster.config().entry_docs;
        let bytes = self.cluster.config().entry_bytes;
        let packs = if items.is_empty() {
            vec![Vec::new()]
        } else {
            pack_items(&items, docs, bytes)
        };
        for (index, pack) in packs.iter().enumerate() {
            let last = index + 1 == packs.len();
            let body = shard_body(pack, l0, last)?;
            crate::link::run_body(&conn, &set.namespace, &set.database, &body).await?;
        }
        let head = self.writer.head(&db.commit_set).await;
        if head > l0 {
            let later = read_commits(&self.cluster, &commit, log_tail_start(l0), head).await?;
            for (commit_lsn, committed) in later {
                let group: Vec<Item> = committed
                    .into_iter()
                    .filter(|item| {
                        shards_for(item.key, db.shard_count, db.shard_count_next).contains(&shard)
                    })
                    .collect();
                let body = shard_body(&group, commit_lsn, true)?;
                crate::link::run_body(&conn, &set.namespace, &set.database, &body).await?;
            }
        }
        let (applied, applied_fence) = self.writer.head_fence(set_id).await;
        let fence = self.writer.fence();
        crate::link::raw(
            &conn,
            &set.namespace,
            &set.database,
            &format!(
                "UPSERT _repl:state SET applied_lsn = {applied}, applied_fence = {applied_fence}, fence = {fence};"
            ),
        )
        .await
        .context("refill position")?;
        self.writer
            .align_copy(set_id, node, applied, applied_fence)
            .await;
        let cursor = if head > l0 { head } else { l0 };
        self.note_cursor(shard, cursor).await;
        Ok(())
    }

    /// Commits after this shard's cursor, in order, through the writer's lanes.
    /// The source is the commit set. No shard `_repl_log` is read.
    async fn replay_tail(&self, set_id: &str) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        let Some((db_id, _, shard)) = shard_set_parts(set_id) else {
            return Ok(());
        };
        if db_id != db.db_id {
            return Ok(());
        }
        let cursor = self.cursor(shard).await.unwrap_or(0);
        let head = self.writer.head(&db.commit_set).await;
        if head <= cursor {
            return Ok(());
        }
        let commit = store::load_set(self.cluster.pool(), &db.commit_set).await?;
        let commits = read_commits(&self.cluster, &commit, cursor + 1, head).await?;
        let set = store::load_set(self.cluster.pool(), set_id).await?;
        let copies = self.cluster.copies(set_id).await?;
        for (commit_lsn, items) in commits {
            let mine: Vec<Item> = items
                .into_iter()
                .filter(|item| {
                    shards_for(item.key, db.shard_count, db.shard_count_next).contains(&shard)
                })
                .collect();
            // Straight onto the copies that answer. This runs from a catch-up
            // lane, so it cannot queue a guarded write back onto that lane,
            // and it does not invent a `_repl_log` row or move `applied_lsn`.
            let body = shard_body(&mine, commit_lsn, true)?;
            let mut took = false;
            for copy in &copies {
                let Ok(Ok(conn)) =
                    tokio::time::timeout(PROBE_DIAL, self.cluster.conn(&copy.node_id, &copy.url))
                        .await
                else {
                    continue;
                };
                if crate::link::run_body(&conn, &set.namespace, &set.database, &body)
                    .await
                    .is_ok()
                {
                    took = true;
                }
            }
            if !took {
                anyhow::bail!("no copy took the commit");
            }
            self.note_cursor(shard, commit_lsn).await;
        }
        Ok(())
    }
}

impl ShardFix for Inner {
    fn refill_copy<'a>(&'a self, set_id: &'a str, node: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move { self.refill_one(set_id, node).await })
    }

    fn replay_after_cursor<'a>(&'a self, set_id: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move { self.replay_tail(set_id).await })
    }
}

struct StoredItem {
    key: i64,
    item: String,
    tag: String,
    rids: Vec<String>,
    body: Body,
    #[allow(dead_code)]
    commit: i64,
}

impl StoredItem {
    fn into_item(self) -> Item {
        Item {
            key: self.key,
            item: self.item,
            tag: self.tag,
            rids: self.rids,
            body: self.body,
            delete: false,
        }
    }
}

fn group_items(items: &[Item], count: i32, next: Option<i32>) -> BTreeMap<i32, Vec<Item>> {
    let mut map: BTreeMap<i32, Vec<Item>> = BTreeMap::new();
    for item in items {
        for shard in shards_for(item.key, count, next) {
            map.entry(shard).or_default().push(item.clone());
        }
    }
    map
}

fn push_manifest(mut body: Body, items: &[Item]) -> anyhow::Result<Body> {
    let listed: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "key": item.key,
                "item": item.item,
                "tag": item.tag,
                "rids": item.rids,
                "body": item.body.logged(),
                "delete": item.delete,
            })
        })
        .collect();
    let param = body.bind_value(Value::Array(listed));
    body.statement(&format!(
        "UPSERT type::thing('_layout_commit', $lsn) CONTENT {{ items: ${param} }};"
    ))
}

fn push_item(body: Body, item: &Item) -> anyhow::Result<Body> {
    if item.delete {
        return body.statement(&format!("DELETE _layout_item:{};", item.key));
    }
    let mut body = body;
    let p_item = body.bind_value(json!(item.item));
    let p_tag = body.bind_value(json!(item.tag));
    let p_rids = body.bind_value(json!(item.rids));
    let p_body = body.bind_value(item.body.logged());
    let key = item.key;
    body.statement(&format!(
        "LET $rows = (SELECT item FROM _layout_item:{key}); LET $have = $rows[0].item; IF $have != NONE AND $have != ${p_item} {{ THROW \"key collision\"; }}; UPSERT _layout_item:{key} CONTENT {{ item: ${p_item}, tag: ${p_tag}, rids: ${p_rids}, body: ${p_body}, commit: $lsn }};"
    ))
}

/// One chunk when the job fits. Otherwise each piece stays within the entry limits.
/// A single statement or item that is already over the byte cap is emitted alone.
fn commit_chunks(
    commit_body: Body,
    items: &[Item],
    max_docs: u32,
    max_bytes: u32,
) -> anyhow::Result<Vec<(Body, Vec<Item>)>> {
    let max_docs = max_docs.max(1);
    let max_bytes = max_bytes.max(1);
    if (items.len() as u32) <= max_docs {
        let whole = finish_chunk(commit_body.clone(), items)?;
        if whole.byte_len() <= max_bytes {
            return Ok(vec![(whole, items.to_vec())]);
        }
    }
    let mut chunks = Vec::new();
    let mut prefix = commit_body.split_bytes(max_bytes);
    let mut carry = prefix.pop().unwrap_or_else(Body::new);
    for piece in prefix {
        chunks.push((push_manifest(piece, &[])?, Vec::new()));
    }
    let mut batch = Vec::new();
    for item in items {
        let mut trial = batch.clone();
        trial.push(item.clone());
        if !batch.is_empty() && !chunk_fits(&carry, &trial, max_docs, max_bytes)? {
            chunks.push((finish_chunk(std::mem::take(&mut carry), &batch)?, batch));
            batch = Vec::new();
        }
        if batch.is_empty() && !chunk_fits(&carry, std::slice::from_ref(item), max_docs, max_bytes)?
        {
            if !carry.is_empty() {
                chunks.push((push_manifest(std::mem::take(&mut carry), &[])?, Vec::new()));
            }
            chunks.push((
                finish_chunk(Body::new(), std::slice::from_ref(item))?,
                vec![item.clone()],
            ));
            continue;
        }
        batch.push(item.clone());
    }
    if !batch.is_empty() || chunks.is_empty() {
        chunks.push((finish_chunk(carry, &batch)?, batch));
    } else if !carry.is_empty() {
        chunks.push((push_manifest(carry, &[])?, Vec::new()));
    }
    Ok(chunks)
}

fn chunk_fits(
    prefix: &Body,
    items: &[Item],
    max_docs: u32,
    max_bytes: u32,
) -> anyhow::Result<bool> {
    if items.len() as u32 > max_docs {
        return Ok(false);
    }
    Ok(finish_chunk(prefix.clone(), items)?.byte_len() <= max_bytes)
}

fn finish_chunk(mut body: Body, items: &[Item]) -> anyhow::Result<Body> {
    for item in items {
        body = push_item(body, item)?;
    }
    push_manifest(body, items)
}

pub(crate) fn entries_from_log(value: &Value, prev_fence: i64) -> Vec<Entry> {
    let rows = match value {
        Value::Array(rows) => rows.clone(),
        Value::Object(_) => vec![value.clone()],
        _ => return Vec::new(),
    };
    let mut parsed = Vec::new();
    for row in rows {
        let Some(lsn) = record_key(row.get("id")) else {
            continue;
        };
        let fence = json_i64(&row, "fence").unwrap_or(0);
        let tag = row
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or("layout")
            .to_string();
        let at = match row.get("at") {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string().trim_matches('"').to_string(),
            None => String::new(),
        };
        let body = row
            .get("body")
            .and_then(|value| Body::from_logged(value).ok())
            .unwrap_or_default();
        parsed.push(Entry {
            lsn,
            prev: lsn.saturating_sub(1),
            prev_fence: 0,
            fence,
            tag,
            at,
            body,
        });
    }
    parsed.sort_by_key(|entry| entry.lsn);
    let mut fence_before = prev_fence;
    for entry in &mut parsed {
        entry.prev = entry.lsn.saturating_sub(1);
        entry.prev_fence = fence_before;
        fence_before = entry.fence;
    }
    parsed
}

/// One shard entry. Each item first removes the record ids its previous version
/// wrote on this shard and this version does not (`_layout_rids:{key}`), so a
/// doc that loses a row loses it here too. A delete removes both lists. The
/// lookup is by key on the shard's own data, so a replay gives the same rows.
fn shard_body(items: &[Item], commit: i64, cursor: bool) -> anyhow::Result<Body> {
    let mut body = Body::new();
    for item in items {
        let key = item.key;
        let rids = body.bind_value(json!(item.rids));
        body = body.statement(&format!(
            "LET $layout_prev = (SELECT VALUE rids FROM _layout_rids:{key})[0] ?? []"
        ))?;
        if item.delete {
            body = body.statement(&format!(
                "FOR $layout_rid IN array::union($layout_prev, ${rids}) {{ DELETE type::record($layout_rid); }}"
            ))?;
            body = body.statement(&format!("DELETE _layout_rids:{key}"))?;
        } else {
            body = body.statement(&format!(
                "FOR $layout_rid IN array::complement($layout_prev, ${rids}) {{ DELETE type::record($layout_rid); }}"
            ))?;
            body = body.append(&item.body);
            body = body.statement(&format!(
                "UPSERT _layout_rids:{key} CONTENT {{ rids: ${rids} }}"
            ))?;
        }
    }
    if cursor {
        body = body.upsert("_layout:cursor", json!({ "commit": commit }));
    }
    Ok(body)
}

fn commit_error(err: anyhow::Error) -> anyhow::Error {
    if err
        .to_string()
        .to_ascii_lowercase()
        .contains("key collision")
    {
        anyhow::anyhow!("key collision")
    } else {
        err
    }
}

fn accept_read(query: &str) -> anyhow::Result<()> {
    let sql = query.trim().trim_end_matches(';').trim();
    if sql.is_empty() || sql.contains(';') {
        anyhow::bail!("read is one select");
    }
    let lower = sql.to_ascii_lowercase();
    let Some(after) = lower.strip_prefix("select") else {
        anyhow::bail!("read is one select");
    };
    if after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        anyhow::bail!("read is one select");
    }
    Ok(())
}

/// One shared item tag is the log entry tag. A mixed or empty pack stays `layout`.
fn entry_tag(items: &[Item]) -> String {
    let Some(first) = items.first() else {
        return "layout".to_string();
    };
    if first.tag.is_empty() || items.iter().any(|item| item.tag != first.tag) {
        return "layout".to_string();
    }
    first.tag.clone()
}

fn span(row: &LayoutRow) -> i32 {
    row.shard_count.max(row.shard_count_next.unwrap_or(0))
}

async fn ensure_schema(
    cluster: &Cluster,
    row: &LayoutRow,
    owner: Option<&Arc<dyn Owner>>,
) -> anyhow::Result<Vec<(String, Vec<String>)>> {
    let mut schemas = Vec::new();
    schemas.push((
        row.commit_set.clone(),
        ensure_one(cluster, &row.commit_set, true, owner).await?,
    ));
    for shard in 0..span(row) {
        let set_id = shard_set_id(&row.db_id, row.epoch, shard);
        schemas.push((
            set_id.clone(),
            ensure_one(cluster, &set_id, false, owner).await?,
        ));
    }
    Ok(schemas)
}

async fn ensure_one(
    cluster: &Cluster,
    set_id: &str,
    commit_set: bool,
    owner: Option<&Arc<dyn Owner>>,
) -> anyhow::Result<Vec<String>> {
    cluster.ensure(set_id).await?;
    let set = store::load_set(cluster.pool(), set_id).await?;
    let copies = cluster.copies(set_id).await?;
    let statements = schema_for(set_id, commit_set, owner).await?;
    let extra = join_schema(&statements);
    for copy in copies {
        // Takeover while a copy is paused or stopped still opens. That copy
        // already has this schema, or it receives it when it is refilled.
        let Ok(Ok(conn)) =
            tokio::time::timeout(PROBE_DIAL, cluster.conn(&copy.node_id, &copy.url)).await
        else {
            continue;
        };
        match tokio::time::timeout(
            PROBE_DIAL,
            crate::link::raw(&conn, &set.namespace, &set.database, &extra),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                return Err(err).with_context(|| format!("schema {set_id}"));
            }
            Err(_) => continue,
        }
    }
    Ok(statements)
}

async fn rebuild_queue(inner: &Inner) -> anyhow::Result<()> {
    let db = inner.db.lock().await.clone();
    let head = inner.writer.head(&db.commit_set).await;
    if head == 0 {
        return Ok(());
    }
    let commit = store::load_set(inner.cluster.pool(), &db.commit_set).await?;
    for shard in 0..span(&db) {
        if inner.trimmed_behind(shard).await? || inner.inherited_trim(shard).await? {
            inner.refill_trimmed(shard).await?;
            continue;
        }
        let cursor = inner.cursor(shard).await.unwrap_or(0);
        if cursor >= head {
            continue;
        }
        let commits = read_commits(&inner.cluster, &commit, cursor + 1, head).await?;
        let mut queue = inner.queue.lock().await;
        for (commit_lsn, items) in commits {
            let mine: Vec<Item> = items
                .into_iter()
                .filter(|item| {
                    shards_for(item.key, db.shard_count, db.shard_count_next).contains(&shard)
                })
                .collect();
            queue.entry(shard).or_default().push(Pending {
                commit: commit_lsn,
                items: mine,
            });
        }
        drop(queue);
        // The copy that acked may be gone. Apply the tail onto the copies that
        // answer now; the queue still covers a copy that comes back later.
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        inner.replay_tail(&set_id).await?;
    }
    Ok(())
}

async fn commit_head(cluster: &Cluster, set: &crate::store::SetRow) -> anyhow::Result<i64> {
    let copies = cluster.copies(&set.set_id).await?;
    let mut best = 0_i64;
    for copy in copies {
        if !node_ready(&copy.url).await {
            continue;
        }
        let conn = cluster.conn(&copy.node_id, &copy.url).await?;
        let (applied, _) = crate::link::state_of(&conn, &set.namespace, &set.database).await?;
        if applied > best {
            best = applied;
        }
    }
    Ok(best)
}

async fn refuse_filled(cluster: &Cluster, set_id: &str) -> anyhow::Result<()> {
    let set = store::load_set(cluster.pool(), set_id).await?;
    for copy in cluster.copies(set_id).await? {
        let conn = cluster.conn(&copy.node_id, &copy.url).await?;
        let (applied, _) = crate::link::state_of(&conn, &set.namespace, &set.database)
            .await
            .unwrap_or((0, 0));
        if applied > 0 {
            anyhow::bail!("refill refuses a database that still has rows");
        }
        let value = crate::link::query_json(
            &conn,
            &set.namespace,
            &set.database,
            "SELECT * FROM _layout:cursor;",
        )
        .await
        .unwrap_or(Value::Null);
        if json_present(&value) {
            anyhow::bail!("refill refuses a database that still has rows");
        }
    }
    Ok(())
}

async fn read_commits(
    cluster: &Cluster,
    set: &crate::store::SetRow,
    from: i64,
    to: i64,
) -> anyhow::Result<BTreeMap<i64, Vec<Item>>> {
    let mut out = BTreeMap::new();
    if from > to {
        return Ok(out);
    }
    let batch = cluster.config().catchup_batch.max(1);
    let copies = cluster.copies(&set.set_id).await?;
    let copy = copies
        .into_iter()
        .find(|copy| copy.state == "in_sync")
        .context("commit set has no in-sync copy")?;
    let conn = cluster.conn(&copy.node_id, &copy.url).await?;
    // A key range per slice: the commit lsn is the record id, so this is a
    // range read in lsn order, never a table scan.
    let batch = i64::from(batch);
    let mut next = from;
    while next <= to {
        let end = next.saturating_add(batch - 1).min(to);
        let sql = format!("SELECT items, <string> id AS id FROM _layout_commit:{next}..={end};");
        let value = crate::link::query_json(&conn, &set.namespace, &set.database, &sql).await?;
        let rows = match value {
            Value::Array(rows) => rows,
            Value::Null | Value::String(_) => Vec::new(),
            other => vec![other],
        };
        for row in rows {
            if let Some(lsn) = record_key(row.get("id")) {
                out.insert(lsn, items_from(row.get("items")));
            }
        }
        if end == i64::MAX {
            break;
        }
        next = end + 1;
    }
    Ok(out)
}

fn items_from(value: Option<&Value>) -> Vec<Item> {
    let Some(Value::Array(rows)) = value else {
        return Vec::new();
    };
    rows.iter().filter_map(|row| item_from(row).ok()).collect()
}

fn item_from(row: &Value) -> anyhow::Result<Item> {
    let body = match row.get("body") {
        Some(value) if !value.is_null() => Body::from_logged(value)?,
        _ => Body::new(),
    };
    let rids = row
        .get("rids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok(Item {
        key: json_i64(row, "key").context("key")?,
        item: row
            .get("item")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        tag: row
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        rids,
        body,
        delete: row.get("delete").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

async fn read_item_table(
    cluster: &Cluster,
    set: &crate::store::SetRow,
) -> anyhow::Result<Vec<StoredItem>> {
    let batch = cluster.config().catchup_batch.max(1);
    let copies = cluster.copies(&set.set_id).await?;
    let copy = copies
        .into_iter()
        .find(|copy| copy.state == "in_sync")
        .context("commit set has no in-sync copy")?;
    let conn = cluster.conn(&copy.node_id, &copy.url).await?;
    // Pages by key: each page starts after the last key read, so a row is
    // read once even while commits are being written. The id is the key.
    let mut from: Option<i64> = None;
    let mut out = Vec::new();
    loop {
        let range = match from {
            None => "_layout_item:..".to_string(),
            Some(key) => format!("_layout_item:{key}.."),
        };
        let sql = format!(
            "SELECT item, tag, rids, body, commit, <string> id AS id FROM {range} LIMIT {batch};"
        );
        let value = crate::link::query_json(&conn, &set.namespace, &set.database, &sql).await?;
        let rows = match value {
            Value::Array(rows) => rows,
            Value::Null => break,
            other => vec![other],
        };
        if rows.is_empty() {
            break;
        }
        let count = rows.len();
        for row in rows {
            let key = json_i64(&row, "key")
                .or_else(|| record_key(row.get("id")))
                .context("item key")?;
            let body = Body::from_logged(row.get("body").unwrap_or(&Value::Null))?;
            let rids = row
                .get("rids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            out.push(StoredItem {
                key,
                item: row
                    .get("item")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                tag: row
                    .get("tag")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                rids,
                body,
                commit: json_i64(&row, "commit").unwrap_or(0),
            });
        }
        if (count as u32) < batch {
            break;
        }
        // Ids are integers: the next page starts at the key after the last one.
        let last = out.last().map(|item| item.key).context("item page")?;
        match last.checked_add(1) {
            Some(next) => from = Some(next),
            None => break,
        }
    }
    Ok(out)
}

fn json_present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

enum CommitLog {
    /// No copy answered. Do not refill on a guess.
    Unread,
    /// The log was trimmed through the head.
    Empty,
    /// The first lsn still in the log.
    At(i64),
}

fn log_id(value: &serde_json::Value) -> Option<i64> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(text) => {
            if text.is_empty() || text == "NONE" || text == "null" || text.contains(' ') {
                return None;
            }
            text.rsplit(|c: char| !c.is_ascii_digit())
                .find(|part| !part.is_empty())
                .and_then(|part| part.parse().ok())
        }
        serde_json::Value::Array(rows) => rows.iter().find_map(log_id),
        serde_json::Value::Object(map) => map
            .get("id")
            .and_then(log_id)
            .or_else(|| map.get("Number").and_then(log_id)),
        serde_json::Value::Bool(_) => None,
    }
}

fn record_key(id: Option<&Value>) -> Option<i64> {
    let id = id?;
    if let Some(n) = id.as_i64() {
        return Some(n);
    }
    if let Some(text) = id.as_str() {
        let num = text.rsplit(':').next().unwrap_or("");
        let num = num.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
        return num.parse().ok();
    }
    json_i64(id, "id").or_else(|| json_i64(id, "Number"))
}

fn json_i64(value: &Value, field: &str) -> Option<i64> {
    let found = match value {
        Value::Array(rows) => rows
            .iter()
            .find_map(|row| row.get(field))
            .or_else(|| rows.first()),
        other => other.get(field),
    };
    match found {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

pub async fn remove_database(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    database: &str,
) -> anyhow::Result<()> {
    let conn = cluster.conn(node_id, url).await?;
    crate::link::exec(
        &conn,
        &format!(
            "USE NS {}; REMOVE DATABASE IF EXISTS {};",
            crate::guard::quote_ident(namespace),
            crate::guard::quote_ident(database)
        ),
    )
    .await?;
    Ok(())
}

/// TCP connect and the health read. A claim bounds each state read to this
/// so a cached socket cannot hold the lease (recover-5 M3).
pub(crate) const PROBE_DIAL: Duration = Duration::from_millis(400);

pub(crate) async fn node_ready(url: &str) -> bool {
    let url = url.to_string();
    tokio::task::spawn_blocking(move || probe(&url))
        .await
        .unwrap_or(false)
}

fn probe(url: &str) -> bool {
    let addr = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let Ok(addr) = addr.parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, PROBE_DIAL) else {
        return false;
    };
    let _ = stream.set_nonblocking(true);
    let started = std::time::Instant::now();
    let deadline = PROBE_DIAL;
    let request = b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n";
    let mut sent = 0_usize;
    let mut buf = [0_u8; 16];
    loop {
        if started.elapsed() > deadline {
            return false;
        }
        if sent < request.len() {
            match stream.write(&request[sent..]) {
                Ok(0) => return false,
                Ok(n) => sent += n,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(_) => return false,
            }
            continue;
        }
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => return buf.starts_with(b"HTTP"),
            Ok(_) => return false,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::accept_read;

    #[test]
    fn read_is_one_select() {
        assert!(accept_read("SELECT * FROM row").is_ok());
        assert!(accept_read("select * from row;").is_ok());
        assert!(accept_read("SELECT * FROM committed").is_ok());
        for sql in [
            "DELETE row",
            "INSERT INTO row",
            "SELECT * FROM row; SELECT * FROM row",
            "UPDATE row SET n = 1",
        ] {
            assert!(accept_read(sql).is_err(), "{sql}");
        }
    }

    #[test]
    fn recovery_backoff_doubles_and_caps() {
        use std::time::Duration;
        let base = Duration::from_millis(1000);
        assert_eq!(super::backoff_delay(base, 1), Duration::from_secs(1));
        assert_eq!(super::backoff_delay(base, 2), Duration::from_secs(2));
        assert_eq!(super::backoff_delay(base, 4), Duration::from_secs(8));
        assert_eq!(super::backoff_delay(base, 7), Duration::from_secs(60));
        assert_eq!(super::backoff_delay(base, 1000), Duration::from_secs(60));
    }

    #[test]
    fn a_small_commit_stays_one_entry() {
        let item = sample_item(1);
        let chunks =
            super::commit_chunks(super::Body::new(), &[item], 256, 4 * 1024 * 1024).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].1.len(), 1);
    }

    #[test]
    fn a_large_commit_splits_on_the_doc_cap() {
        let items: Vec<_> = (0..300).map(sample_item).collect();
        let chunks = super::commit_chunks(super::Body::new(), &items, 256, u32::MAX).unwrap();
        assert_eq!(chunks.len(), 2, "{}", chunks.len());
        assert_eq!(chunks[0].1.len(), 256);
        assert_eq!(chunks[1].1.len(), 44);
        for (body, packed) in &chunks {
            assert!(body.byte_len() > 0);
            assert!(packed.len() <= 256);
        }
    }

    #[test]
    fn one_oversized_item_is_still_emitted() {
        let item = sample_item(7);
        let chunks = super::commit_chunks(super::Body::new(), &[item], 256, 1).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].1.len(), 1);
    }

    #[test]
    fn log_rows_keep_order_and_the_previous_fence() {
        let value = serde_json::json!([
            {"id": "_repl_log:8", "fence": 4, "tag": "layout", "at": "2026-10-08T00:00:00Z", "body": {"statements": ["UPSERT row:1 SET n = 1;"], "params": {}}},
            {"id": "_repl_log:7", "fence": 3, "tag": "layout", "at": "2026-10-08T00:00:00Z", "body": {"statements": ["UPSERT row:1 SET n = 1;"], "params": {}}}
        ]);
        let entries = super::entries_from_log(&value, 2);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].lsn, 7);
        assert_eq!(entries[0].prev, 6);
        assert_eq!(entries[0].prev_fence, 2);
        assert_eq!(entries[1].prev_fence, 3);
        assert_eq!(entries[1].fence, 4);
    }

    fn sample_item(n: i64) -> super::Item {
        super::Item {
            key: n,
            item: format!("item:{n}"),
            tag: "job".into(),
            rids: vec![format!("row:{n}")],
            body: super::Body::new().upsert(&format!("row:{n}"), serde_json::json!({"n": n})),
            delete: false,
        }
    }

    struct SchemaOwner;

    impl crate::hooks::Owner for SchemaOwner {
        fn schema<'a>(
            &'a self,
            _set: &'a str,
        ) -> crate::hooks::BoxFut<'a, anyhow::Result<Vec<String>>> {
            Box::pin(async { Ok(vec!["DEFINE TABLE IF NOT EXISTS owner_probe;".into()]) })
        }
        fn rebuild<'a>(&'a self, _set: &'a str) -> crate::hooks::BoxFut<'a, anyhow::Result<()>> {
            Box::pin(async { Ok(()) })
        }
        fn lost<'a>(
            &'a self,
            _set: &'a str,
            _tags: &'a [String],
        ) -> crate::hooks::BoxFut<'a, anyhow::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn schema_for_commit_vs_shard() {
        let owner: std::sync::Arc<dyn crate::hooks::Owner> = std::sync::Arc::new(SchemaOwner);
        let commit = super::schema_for("graph:ws", true, Some(&owner))
            .await
            .unwrap();
        let joined = super::join_schema(&commit);
        assert!(joined.contains("_layout_item"), "{joined}");
        assert!(joined.contains("owner_probe"), "{joined}");
        assert!(!joined.contains("_layout_rids"), "{joined}");
        let shard = super::schema_for("search:ws:1:0", false, Some(&owner))
            .await
            .unwrap();
        let joined = super::join_schema(&shard);
        assert!(joined.contains("_layout_rids"), "{joined}");
        assert!(!joined.contains("_layout_item"), "{joined}");
        assert!(joined.contains("owner_probe"), "{joined}");
    }

    #[test]
    fn a_plain_id_is_not_a_shard() {
        assert!(super::shard_set_parts("rabc").is_none());
        assert!(super::shard_set_parts("db1:commit").is_none());
        assert!(super::shard_set_parts(":1:0").is_none());
        assert!(super::shard_set_parts("db1:1:-1").is_none());
        assert_eq!(super::shard_set_parts("db1:1:0"), Some(("db1", 1, 0)));
        assert_eq!(super::shard_set_parts("a:b:2:3"), Some(("a:b", 2, 3)));
    }

    #[test]
    fn a_shard_row_matches_its_epoch_and_index() {
        assert!(super::shard_index_matches(1, 2, None, 1, 0));
        assert!(super::shard_index_matches(1, 2, None, 1, 1));
        assert!(!super::shard_index_matches(1, 2, None, 1, 2));
        assert!(!super::shard_index_matches(1, 2, None, 2, 0));
        assert!(super::shard_index_matches(1, 2, Some(4), 1, 3));
        assert!(!super::shard_index_matches(1, 2, Some(4), 1, 4));
    }
}

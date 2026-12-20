//! Layout: one commit set, shard sets keyed by an integer, queued apply, refill.
//! No page, doc, or field hash. The caller supplies `key`.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

/// A shard body every copy refused (scale-audit M7, D6): parked, not sent
/// again. Word search lacks the item until an operator fixes the schema and
/// refills the shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parked {
    /// The commit the body belongs to.
    pub commit: i64,
    /// The item the refused entry carried.
    pub key: i64,
    /// Why every copy refused it: the engine's error, on the first copy.
    pub reason: String,
}

struct Pending {
    commit: i64,
    /// The commit's fence: with `commit`, what the shard cursor names (D5).
    fence: i64,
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
    /// Shards a refill is filling, with how many refills hold the mark. A
    /// write to one of them queues its commit for the pump instead of waiting
    /// for the apply lock the refill holds (review H6).
    refilling: std::sync::Mutex<HashMap<i32, u32>>,
    /// Per shard, the bodies every copy refused, by `(commit, key)` (review
    /// M7, D6): not sent again, and what the set's `parked` reason stands for.
    parked: tokio::sync::Mutex<BTreeMap<i32, Vec<Parked>>>,
    /// Bodies parked so far, by the pump or by a refill.
    parks: AtomicU64,
    /// Per shard, the pump's back-off after parks in a row: how many in a
    /// row, and until when the pump leaves the shard alone.
    park_backoff: std::sync::Mutex<HashMap<i32, (u32, Instant)>>,
    /// Last TCP probe. The write path trusts this and does not dial.
    probes: tokio::sync::Mutex<HashMap<String, bool>>,
    /// Shard cursor last applied by this process. A missing shard is unknown.
    cursors: tokio::sync::Mutex<HashMap<i32, i64>>,
    /// Shards whose queue the open could not rebuild, with the pump's
    /// back-off for the next try: how many tries failed in a row, when the
    /// next is due, and the last error. The open goes on — the writer is up,
    /// and `cached_lag` reads the shard as unknown until then — and the pump
    /// rebuilds the shard once a commit copy answers (scale-audit M10).
    rebuild_waiting: tokio::sync::Mutex<BTreeMap<i32, (u32, Instant, String)>>,
    /// This open moved the layout to a new epoch (review H7). The new epoch's
    /// copies were opened `joining`, and the queue rebuild makes them
    /// `in_sync` once a shard is at the head (scale-audit L6).
    flipped: bool,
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
    /// `repl_node.state` as the monitor last wrote it (step 11). Reloaded on
    /// `NOTIFY repl_map`. A copy on a `down` node gets no entries and no
    /// catch-up, even when this process's own probe still reaches it.
    node_states: tokio::sync::Mutex<HashMap<String, String>>,
    /// When each node went `down`, from `repl_node.state_at`, for the
    /// replacement delay (step 12). Postgres's time, not this process's, so a
    /// writer takeover does not restart the delay (monitor review M4).
    down_since: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// Since when this process's own probe has reached each node without a
    /// miss. A node whose row stays `down` while this has run for
    /// `REPL_DOWN_MS` is treated as up: no monitor is correcting the row
    /// (monitor review M6).
    /// Per node: `(first, last)` probe that reached it with no miss between.
    /// Only a recent `last` counts: a probe that has not run lately says
    /// nothing about the node now.
    reach_since: std::sync::Mutex<HashMap<String, (std::time::Instant, std::time::Instant)>>,
    /// Wakes the probe task for a round now. The node watch only signals: a
    /// round can run a whole refill, and the watch must stay free to see the
    /// next `down` (monitor review M3).
    kick: tokio::sync::Notify,
    /// Wakes the placement task (step 12): on node state/membership changes or
    /// `repl_set`/`repl_copy` notices.
    place_kick: tokio::sync::Notify,
    /// Per-set steady-state placement cache `(copies, ack, pool_nodes_digest)`
    /// so unchanged sets skip `ranking` and `load_copies` (H16).
    place_cache: std::sync::Mutex<HashMap<String, (i32, i32, u64)>>,
    /// When placement first saw each copy `failed{refused_again}`, `(set,
    /// node)`. Past `REPL_REALLOCATE_DELAY_MS` the copy counts as absent
    /// (scale-audit M8). This process's clock: a new writer starts counting
    /// when it first places the set.
    refused_again_since: std::sync::Mutex<HashMap<(String, String), std::time::Instant>>,
    /// Test hooks: a probe round waits at its start while `probe_held` is
    /// set, standing in for a long refill, and raises `probe_waiting`.
    #[cfg(feature = "fault")]
    probe_held: AtomicBool,
    #[cfg(feature = "fault")]
    probe_waiting: AtomicBool,
}

/// Longest wait between recovery attempts of one copy that keeps failing.
const RECOVER_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// Wait after the `failures`-th recovery failure in a row: `base`, then
/// doubled each time, capped at `RECOVER_BACKOFF_MAX`.
pub(crate) fn backoff_delay(base: Duration, failures: u32) -> Duration {
    backoff_capped(base, failures, RECOVER_BACKOFF_MAX)
}

fn backoff_capped(base: Duration, failures: u32, cap: Duration) -> Duration {
    base.saturating_mul(1_u32 << failures.saturating_sub(1).min(16))
        .min(cap)
}

/// One tick of the pump: how often it drains a shard with queued commits.
const PUMP_TICK: Duration = Duration::from_millis(200);

/// Longest the pump leaves a shard alone after it parked bodies in a row
/// (scale-audit M7, D6).
const PARK_BACKOFF_MAX: Duration = Duration::from_secs(10);

/// Parked bodies remembered per shard. Past it the oldest go; the count of
/// parks keeps.
const PARKED_KEEP: usize = 4096;

/// How long a refill, a queue rebuild or a replay waits for the commit copy
/// it reads: `wait_through` for it to hold the head, and at open
/// `commit_source` for any copy to answer its state read. A copy whose
/// socket gate is busy for one 400 ms pass answers a later one (scale-audit
/// M10).
const WAIT_THROUGH: Duration = Duration::from_secs(10);

/// Wait before the pump's next try at a shard queue the open could not
/// rebuild, after the `failures`-th failure in a row, doubled each time up
/// to `RECOVER_BACKOFF_MAX` (scale-audit M10).
const REBUILD_BACKOFF: Duration = Duration::from_secs(1);

/// How long the pump leaves a shard alone after its `streak`-th park in a
/// row: one tick, so a first park costs nothing and only a repeat backs
/// off, doubled each time, capped at `PARK_BACKOFF_MAX`.
fn park_backoff(streak: u32) -> Duration {
    backoff_capped(PUMP_TICK, streak, PARK_BACKOFF_MAX)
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
pub fn shard_for(key: i64, shard_count: i32) -> anyhow::Result<i32> {
    if shard_count < 1 {
        anyhow::bail!("invalid shard_count {shard_count} (must be >= 1)");
    }
    Ok(key.rem_euclid(shard_count as i64) as i32)
}

/// Current shard, and the next layout's shard when that modulus differs.
pub fn shards_for(
    key: i64,
    shard_count: i32,
    shard_count_next: Option<i32>,
) -> anyhow::Result<Vec<i32>> {
    let mut out = vec![shard_for(key, shard_count)?];
    if let Some(next) = shard_count_next {
        let extra = shard_for(key, next)?;
        if extra != out[0] {
            out.push(extra);
        }
    }
    Ok(out)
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

/// True when `set_id` is some database's commit set: `layout_db.commit_set`.
/// The id says nothing: Venus names its commit sets `graph:{ws}` (step 13
/// found `lost` never called because of a name check here).
pub async fn is_commit_set(pool: &sqlx::PgPool, set_id: &str) -> anyhow::Result<bool> {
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

/// Split items into entries of at most `max_docs` and `max_bytes`. The items
/// are moved into their packs, not copied (scale-audit L12).
pub fn pack_items(items: Vec<Item>, max_docs: u32, max_bytes: u32) -> Vec<Vec<Item>> {
    let mut packs = Vec::new();
    let mut current: Vec<Item> = Vec::new();
    let mut bytes = 0_u32;
    for item in items {
        let size = item_bytes(&item);
        let full = !current.is_empty()
            && (current.len() as u32 >= max_docs || bytes.saturating_add(size) > max_bytes);
        if full {
            packs.push(std::mem::take(&mut current));
            bytes = 0;
        }
        bytes = bytes.saturating_add(size);
        current.push(item);
    }
    if !current.is_empty() {
        packs.push(current);
    }
    packs
}

/// Count one copy of each item's body in `items`: every clone of an item
/// copies its body (scale-audit L12; fault builds count, others do nothing).
fn note_item_copies(items: &[Item]) {
    crate::body::note_body_copies(items.iter().filter(|item| !item.body.is_empty()).count());
}

fn item_bytes(item: &Item) -> u32 {
    let n = if item.delete {
        item.rids.iter().map(|rid| rid.len() + 8).sum()
    } else {
        item.body.logged_len() as usize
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
DEFINE FIELD IF NOT EXISTS fence ON _layout_commit TYPE option<int>;
"#;

/// `_layout_rids:{key}` holds the record ids this shard last wrote for that item,
/// so the next version can delete the ones it no longer writes.
const CURSOR_DDL: &str = r#"
DEFINE TABLE IF NOT EXISTS _layout SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS commit ON _layout TYPE int;
DEFINE FIELD IF NOT EXISTS fence ON _layout TYPE option<int>;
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
        let mut row = store::load_layout(cluster.pool(), db_id).await?;
        // Lease first: a process that does not hold it writes nothing, not
        // even idempotent DDL. The writer reads each copy's position before
        // `ensure`; a database that does not exist yet reads as 0.
        let mut tries = 0;
        let mut flipped = false;
        let (writer, schemas, homes) = loop {
            let mut writer = cluster
                .claim(&row.commit_set, holder)
                .await?
                .context("commit set lease is held")?;
            if let Some(owner) = owner.as_ref() {
                writer.set_owner(Arc::clone(owner));
            }
            // The commit set restarted from lsn 0 (every copy was wiped and
            // the owner rebuilds it). Shard cursors still name commits of the
            // old history, so the shards move to a new epoch, empty, and the
            // rebuilt commits fill them (review H7). A new layout also starts
            // empty: its shards hold no history, so it does not move.
            if writer.restarted(&row.commit_set)
                && shard_history(&cluster, &row).await != Some(false)
            {
                row = flip_epoch(&cluster, &row).await?;
                flipped = true;
            }
            let schemas = ensure_schema(&cluster, &row, owner.as_ref()).await?;
            let mut homes = HashMap::new();
            let mut attached = Ok(());
            for shard in 0..span(&row) {
                let set_id = shard_set_id(&row.db_id, row.epoch, shard);
                if let Err(err) = writer.attach(&set_id).await {
                    attached = Err(err);
                    break;
                }
                let set = store::load_set(cluster.pool(), &set_id).await?;
                let copies = cluster
                    .copies(&set_id)
                    .await?
                    .into_iter()
                    .map(|copy| (copy.node_id, copy.url))
                    .collect();
                homes.insert(set_id, (set, copies));
            }
            match attached {
                Ok(()) => break (writer, schemas, homes),
                // A shard copy stores a higher fence than the lease gave
                // (review L8). Raise it past that and claim everything again.
                Err(err) => {
                    let (lease, fence) = (writer.lease_name().to_string(), writer.fence());
                    drop(writer);
                    cluster
                        .fence_past(&lease, holder, fence, &err, &mut tries)
                        .await
                        .ok_or(err)?;
                }
            }
        };
        for (set_id, schema) in schemas {
            writer.set_schema(&set_id, schema).await;
        }
        // Shard sets of an earlier epoch are removed once their databases are
        // gone. A node that does not answer keeps its row for the next open.
        drop_old_epochs(&cluster, &row).await;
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
            refilling: std::sync::Mutex::new(HashMap::new()),
            parked: tokio::sync::Mutex::new(BTreeMap::new()),
            parks: AtomicU64::new(0),
            park_backoff: std::sync::Mutex::new(HashMap::new()),
            probes: tokio::sync::Mutex::new(HashMap::new()),
            cursors: tokio::sync::Mutex::new(HashMap::new()),
            rebuild_waiting: tokio::sync::Mutex::new(BTreeMap::new()),
            flipped,
            pump_held: AtomicBool::new(false),
            refill_held: AtomicBool::new(false),
            refill_waiting: AtomicBool::new(false),
            #[cfg(feature = "fault")]
            tcp_probes: tokio::sync::Mutex::new(HashMap::new()),
            homes,
            node_states: tokio::sync::Mutex::new(HashMap::new()),
            down_since: std::sync::Mutex::new(HashMap::new()),
            reach_since: std::sync::Mutex::new(HashMap::new()),
            kick: tokio::sync::Notify::new(),
            place_kick: tokio::sync::Notify::new(),
            place_cache: std::sync::Mutex::new(HashMap::new()),
            refused_again_since: std::sync::Mutex::new(HashMap::new()),
            #[cfg(feature = "fault")]
            probe_held: AtomicBool::new(false),
            #[cfg(feature = "fault")]
            probe_waiting: AtomicBool::new(false),
        });
        inner.reload_nodes().await;
        let fix: Arc<dyn crate::writer::ShardFix> = inner.clone();
        inner.writer.set_shard_fix(Arc::downgrade(&fix));
        drop(fix);
        // Best effort (M10): a shard it could not rebuild waits for the pump.
        rebuild_queue(&inner).await;
        let stop = Arc::new(AtomicBool::new(false));
        let pump = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) && !inner.writer.is_stopped() {
                    tokio::time::sleep(PUMP_TICK).await;
                    if stop.load(Ordering::Relaxed) || inner.writer.is_stopped() {
                        break;
                    }
                    if inner.pump_held.load(Ordering::Relaxed) {
                        continue;
                    }
                    // A shard whose queue the open could not rebuild is
                    // rebuilt once its back-off ends (M10), before what is
                    // queued is applied.
                    for shard in inner.rebuild_due().await {
                        if inner.writer.is_stopped() {
                            break;
                        }
                        if inner.park_waiting(shard) {
                            continue;
                        }
                        inner.rebuild_waiting_shard(shard).await;
                    }
                    let shards: Vec<i32> = inner.queue.lock().await.keys().copied().collect();
                    for shard in shards {
                        if inner.writer.is_stopped() {
                            break;
                        }
                        // A shard that parked bodies in a row is left alone
                        // until its back-off ends (review M7, D6).
                        if inner.park_waiting(shard) {
                            continue;
                        }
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
                let mut verified = std::time::Instant::now();
                while !stop.load(Ordering::Relaxed) && !inner.writer.is_stopped() {
                    tokio::select! {
                        _ = tokio::time::sleep(inner.cluster.config().probe) => {}
                        _ = inner.kick.notified() => {}
                    }
                    if stop.load(Ordering::Relaxed) || inner.writer.is_stopped() {
                        break;
                    }
                    inner.probe_all().await;
                    if inner.writer.is_stopped() {
                        break;
                    }
                    // Row checks between copies (review L3, D15).
                    let every = inner.cluster.config().verify;
                    if !every.is_zero() && verified.elapsed() >= every {
                        verified = std::time::Instant::now();
                        inner.verify_all().await;
                    }
                }
            })
        };
        // Position sweep (step 11), on its own task so its reads never hold
        // up a probe tick (step 11 review, issue 3).
        let sweep = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                let every = inner.cluster.config().sweep;
                if every.is_zero() {
                    return;
                }
                while !stop.load(Ordering::Relaxed) && !inner.writer.is_stopped() {
                    tokio::time::sleep(every).await;
                    if stop.load(Ordering::Relaxed) || inner.writer.is_stopped() {
                        break;
                    }
                    if let Err(err) = inner.sweep().await {
                        eprintln!("surrealastic: position sweep: {err:#}");
                    }
                }
            })
        };
        // Placement (step 12): on every node snapshot, and on the probe timer
        // while a node is `down`, so a replacement starts once the delay ends.
        let place = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                if !inner.cluster.config().place {
                    return;
                }
                if inner.writer.is_stopped() {
                    return;
                }
                inner.place_all().await;
                while !stop.load(Ordering::Relaxed) && !inner.writer.is_stopped() {
                    let timed = tokio::select! {
                        _ = tokio::time::sleep(inner.cluster.config().probe.max(Duration::from_millis(200))) => true,
                        _ = inner.place_kick.notified() => false,
                    };
                    if stop.load(Ordering::Relaxed) || inner.writer.is_stopped() {
                        break;
                    }
                    let anyone_down = !inner
                        .down_since
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .is_empty();
                    // A `failed{refused_again}` copy is timed for the same
                    // delay (scale-audit M8).
                    let refused_again = !inner
                        .refused_again_since
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .is_empty();
                    if timed && !anyone_down && !refused_again {
                        continue;
                    }
                    inner.place_all().await;
                }
            })
        };
        let watch = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move { watch_nodes(inner, stop).await })
        };
        let mut tasks = vec![pump, probe, sweep, place, watch];
        let commit_set = inner.db.lock().await.commit_set.clone();
        if inner.writer.is_quorum_pending(&commit_set).await {
            let inner = Arc::clone(&inner);
            tasks.push(tokio::spawn(async move {
                let _ = inner.writer.resolve_quorum(&commit_set).await;
            }));
        }
        Ok(Self { inner, stop, tasks })
    }

    /// `true` once the writer has lost its lease or been fenced.
    pub fn is_stopped(&self) -> bool {
        self.inner.writer.is_stopped()
    }

    /// Maximum byte size of a single search item (`REPL_ENTRY_BYTES / 4`).
    pub fn max_item_bytes(&self) -> u32 {
        max_item_bytes(self.inner.cluster.config().entry_bytes)
    }

    /// Byte size of an item's body as measured against `max_item_bytes`.
    pub fn item_byte_len(body: &Body) -> u32 {
        body.byte_len()
    }

    /// Commit, then apply. The number returned is the last commit lsn.
    /// A job that fits in one entry stays one entry. A larger job is several
    /// entries, each within the entry limits, and each committed chunk is
    /// fanned out under its own lsn as soon as it commits (review H8 / D3).
    pub async fn write(&self, commit_body: Body, items: Vec<Item>) -> anyhow::Result<i64> {
        let docs = self.inner.cluster.config().entry_docs;
        let bytes = self.inner.cluster.config().entry_bytes;
        let tag = entry_tag(&items);
        let chunks = commit_chunks(commit_body, items, docs, bytes)?;
        let commit_set = self.db().await.commit_set;
        let inner = Arc::clone(&self.inner);
        let mut last = 0_i64;
        for (body, chunk_items) in chunks {
            let lsn = match self.inner.writer.write(&commit_set, body, &tag).await {
                Ok(lsn) => lsn,
                Err(err) => return Err(commit_error(err)),
            };
            last = lsn;
            // Every commit this writer issues carries its fence (D5).
            let fence = inner.writer.fence();
            inner.fan_out(lsn, fence, chunk_items).await;
        }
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

    /// The shards whose queue this process could not rebuild yet, in shard
    /// order, each with the last error: what the pump keeps retrying with a
    /// back-off (scale-audit M10). Nothing is queued for them.
    pub async fn rebuild_waiting(&self) -> Vec<(i32, String)> {
        self.inner
            .rebuild_waiting
            .lock()
            .await
            .iter()
            .map(|(shard, (_, _, why))| (*shard, why.clone()))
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
            let ready = self.inner.probes.lock().await.get(&node).copied() != Some(false)
                && !self.inner.node_down(&node).await;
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
            if let Err(err) = self
                .inner
                .writer
                .catch_up_copy(set_id, &node, None, None)
                .await
            {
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

    /// Test hook: the next refill stops after it built every copy, before the
    /// switch, until released.
    #[cfg(feature = "fault")]
    pub fn hold_switch(&self, held: bool) {
        self.inner.cluster.hold_switch(held);
    }

    /// Test hook: a refill is waiting before its switch.
    #[cfg(feature = "fault")]
    pub fn switch_waiting(&self) -> bool {
        self.inner.cluster.switch_waiting()
    }

    /// Test hook: refill one shard copy now, as a `divergent` reply would.
    #[cfg(feature = "fault")]
    pub async fn refill_copy_now(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        self.inner.refill_one(set_id, node).await.map(|_| ())
    }

    /// Test hook: run the row check (review L3) on the commit set and every
    /// shard now.
    #[cfg(feature = "fault")]
    pub async fn verify_now(&self) {
        self.inner.verify_all().await;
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

    /// How long `node` has been `down` as this layout last read it, for the
    /// replacement delay. `None` when it is not `down`.
    pub fn down_for(&self, node: &str) -> Option<Duration> {
        self.inner
            .down_since
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(node)
            .map(|at| at.elapsed())
    }

    /// Store copy positions in `repl_copy` now (the sweep's work).
    pub async fn sweep_now(&self) -> anyhow::Result<usize> {
        self.inner.sweep().await
    }

    /// Test hook: copies the position sweep remembers.
    #[cfg(feature = "fault")]
    pub fn swept_copies(&self) -> usize {
        self.inner.writer.swept_copies()
    }

    /// Test hook: hold every probe round at its start.
    #[cfg(feature = "fault")]
    pub fn hold_probe(&self, held: bool) {
        self.inner.probe_held.store(held, Ordering::Relaxed);
    }

    /// Test hook: a probe round is waiting on `hold_probe`.
    #[cfg(feature = "fault")]
    pub fn probe_waiting(&self) -> bool {
        self.inner.probe_waiting.load(Ordering::Relaxed)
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

    /// Test hook: the set's writes still gate on `resolve_quorum` (D11, H9).
    #[cfg(feature = "fault")]
    pub async fn is_quorum_pending(&self, set_id: &str) -> bool {
        self.inner.writer.is_quorum_pending(set_id).await
    }

    /// Test hook: the probe is skipping this copy after a failed catch-up.
    #[cfg(feature = "fault")]
    pub async fn in_backoff(&self, set_id: &str, node: &str) -> bool {
        self.inner.writer.in_backoff(set_id, node).await
    }

    /// Test hook: the writer's memory of a copy's state (`in_sync`,
    /// `lagging`, `refused`, `failed`, `joining`), to compare with Postgres.
    #[cfg(feature = "fault")]
    pub async fn copy_state(&self, set_id: &str, node: &str) -> Option<String> {
        self.inner.writer.copy_state(set_id, node).await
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

    /// Test hook: the bodies every copy refused and this shard parked, by
    /// `(commit, key)` (scale-audit M7, D6).
    #[cfg(feature = "fault")]
    pub async fn parked(&self, shard: i32) -> Vec<Parked> {
        self.inner
            .parked
            .lock()
            .await
            .get(&shard)
            .cloned()
            .unwrap_or_default()
    }

    /// Test hook: bodies parked so far, by the pump or by a refill.
    #[cfg(feature = "fault")]
    pub fn parks(&self) -> u64 {
        self.inner.parks.load(Ordering::Relaxed)
    }

    /// Test hook: the wait the last park left on `shard`, for the pump:
    /// zero when no park is in a row.
    #[cfg(feature = "fault")]
    pub fn park_backoff(&self, shard: i32) -> Duration {
        self.inner.park_delay(shard)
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

    /// Trim one set this layout's writer holds. A shard set keeps its floor row.
    pub async fn retain_set(&self, set_id: &str) -> anyhow::Result<()> {
        self.inner.writer.retain(set_id).await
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

    /// Mark `shard` as being refilled until the returned guard drops.
    fn begin_refill(&self, shard: i32) -> RefillMark<'_> {
        *self
            .refilling
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entry(shard)
            .or_insert(0) += 1;
        RefillMark { inner: self, shard }
    }

    fn is_refilling(&self, shard: i32) -> bool {
        self.refilling
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .contains_key(&shard)
    }

    /// Drop the queued commits a refill already wrote: those at or below the
    /// cursor every refilled copy reached. Later ones stay, in order.
    async fn prune_queue(&self, shard: i32, cursor: i64) {
        let mut queue = self.queue.lock().await;
        if let Some(list) = queue.get_mut(&shard) {
            list.retain(|pending| pending.commit > cursor);
            if list.is_empty() {
                queue.remove(&shard);
            }
        }
    }

    /// Every copy refused the bodies of `keys` at `commit` (scale-audit M7,
    /// D6): they are parked, not sent again. The shard's dead-letter list
    /// records why, the set reads `parked`, and the pump backs off. A park
    /// of the same `(commit, key)` replaces the earlier one.
    async fn park(&self, shard: i32, set_id: &str, commit: i64, keys: &[i64], reason: &str) {
        self.parks.fetch_add(1, Ordering::Relaxed);
        let reason: String = reason.chars().take(512).collect();
        let mut parked = self.parked.lock().await;
        let list = parked.entry(shard).or_default();
        let was_empty = list.is_empty();
        for key in keys {
            let entry = Parked {
                commit,
                key: *key,
                reason: reason.clone(),
            };
            match list.binary_search_by_key(&(commit, *key), |p| (p.commit, p.key)) {
                Ok(at) => list[at] = entry,
                Err(at) => list.insert(at, entry),
            }
        }
        if list.len() > PARKED_KEEP {
            let excess = list.len() - PARKED_KEEP;
            list.drain(..excess);
        }
        drop(parked);
        // The set is marked on the first park of a run; `probe_set` marks it
        // again if a copy lost the reason to a failure of its own.
        if was_empty {
            let _ = self.writer.park_set(set_id, true).await;
        }
        let mut backoff = self
            .park_backoff
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let streak = backoff
            .get(&shard)
            .map_or(1, |(streak, _)| streak.saturating_add(1));
        backoff.insert(shard, (streak, Instant::now() + park_backoff(streak)));
        eprintln!("surrealastic: parked commit {commit} of {set_id}, items {keys:?}: {reason}");
    }

    /// `keys` landed on `shard` (a later version of each, or a refill's
    /// write): the shard lacks them no more, so their parks go. When nothing
    /// is left, the set is not `parked` and the back-off ends.
    async fn landed(&self, shard: i32, set_id: &str, keys: &[i64]) {
        if keys.is_empty() {
            return;
        }
        let keys: std::collections::HashSet<i64> = keys.iter().copied().collect();
        let mut parked = self.parked.lock().await;
        let Some(list) = parked.get_mut(&shard) else {
            return;
        };
        let before = list.len();
        list.retain(|p| !keys.contains(&p.key));
        if list.len() == before {
            return;
        }
        let empty = list.is_empty();
        drop(parked);
        if empty {
            self.unpark(shard, set_id).await;
        }
    }

    /// The items of `commit` this shard has not parked.
    async fn unparked(&self, shard: i32, commit: i64, items: &[Item]) -> Vec<Item> {
        let parked = self.parked.lock().await;
        let unparked = match parked.get(&shard) {
            Some(list) if !list.is_empty() => items
                .iter()
                .filter(|item| !list.iter().any(|p| p.commit == commit && p.key == item.key))
                .cloned()
                .collect(),
            _ => items.to_vec(),
        };
        note_item_copies(&unparked);
        unparked
    }

    /// A commit of `shard` applied with nothing parked: its back-off ends.
    fn park_forgive(&self, shard: i32) {
        self.park_backoff
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&shard);
    }

    /// The pump leaves `shard` alone until its back-off ends (D6).
    fn park_waiting(&self, shard: i32) -> bool {
        self.park_backoff
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&shard)
            .is_some_and(|(_, until)| Instant::now() < *until)
    }

    /// The wait a park last left on `shard`: zero when none is in a row.
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    fn park_delay(&self, shard: i32) -> Duration {
        self.park_backoff
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&shard)
            .map_or(Duration::ZERO, |(streak, _)| park_backoff(*streak))
    }

    /// Nothing is parked on `shard` any more: the list, the back-off and the
    /// set's `parked` reason go.
    async fn unpark(&self, shard: i32, set_id: &str) {
        self.parked.lock().await.remove(&shard);
        self.park_forgive(shard);
        let _ = self.writer.park_set(set_id, false).await;
    }

    async fn fan_out(self: &Arc<Self>, commit: i64, fence: i64, items: Vec<Item>) {
        let db = self.db.lock().await.clone();
        let mut grouped = match group_items(items, db.shard_count, db.shard_count_next) {
            Ok(grouped) => grouped,
            Err(err) => {
                eprintln!("surrealastic: fan_out {}: {err:#}", db.db_id);
                return;
            }
        };
        let mut jobs = Vec::new();
        for shard in 0..span(&db) {
            let set_id = shard_set_id(&db.db_id, db.epoch, shard);
            self.note_health(&set_id, false).await;
            // Each shard's group is taken out of the map, not copied from it.
            let group = grouped.remove(&shard).unwrap_or_default();
            jobs.push((shard, group));
        }
        let mut set = JoinSet::new();
        for (shard, group) in jobs {
            let inner = Arc::clone(self);
            set.spawn(async move { inner.apply_in_order(shard, commit, fence, group).await });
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
    async fn apply_in_order(
        &self,
        shard: i32,
        commit: i64,
        fence: i64,
        items: Vec<Item>,
    ) -> anyhow::Result<()> {
        let lock = self.shard_apply(shard);
        // A refill holds this lock for as long as it fills the shard. The
        // commit is already acked: queue it behind the refill, and the pump
        // applies it in order afterwards, instead of holding the write.
        let held = if self.is_refilling(shard) {
            None
        } else {
            tokio::time::timeout(APPLY_WAIT, lock.lock()).await.ok()
        };
        let Some(_guard) = held else {
            self.queue
                .lock()
                .await
                .entry(shard)
                .or_default()
                .push(Pending {
                    commit,
                    fence,
                    items,
                });
            return Ok(());
        };
        let result = async {
            self.drain_queue(shard).await?;
            self.apply_group(shard, commit, fence, &items).await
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
                    fence,
                    items,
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
            let cursor = self.refill_trimmed(shard).await?;
            self.prune_queue(shard, cursor).await;
        }
        loop {
            // The head stays queued while it applies (a queue rebuild skips
            // the commits it sees queued); only its items are taken out, so
            // nothing is copied (scale-audit L12). This shard's apply lock
            // is held, so no other holder of it touches the list meanwhile;
            // a write that queues behind it can only append.
            let pending = {
                let mut queue = self.queue.lock().await;
                let Some(first) = queue.get_mut(&shard).and_then(|list| list.first_mut()) else {
                    return Ok(());
                };
                Pending {
                    commit: first.commit,
                    fence: first.fence,
                    items: std::mem::take(&mut first.items),
                }
            };
            let applied = self
                .apply_group(shard, pending.commit, pending.fence, &pending.items)
                .await;
            let mut queue = self.queue.lock().await;
            // The entry whose items were taken out is the one with this
            // commit and no items: it goes on failure, and goes away on success.
            let taken = |p: &Pending| p.commit == pending.commit && p.items.is_empty();
            if applied.is_err() {
                let list = queue.entry(shard).or_default();
                match list.first_mut() {
                    Some(first) if taken(first) => first.items = pending.items,
                    _ => list.insert(0, pending),
                }
            } else if let Some(list) = queue.get_mut(&shard) {
                if list.first().is_some_and(taken) {
                    list.remove(0);
                }
                if list.is_empty() {
                    queue.remove(&shard);
                }
            }
            applied?;
        }
    }

    /// Apply one commit to one shard. A pack every copy refuses is parked
    /// and the commit still moves the cursor (scale-audit M7, D6): the
    /// shard is not held behind a body that will never land. Any other
    /// failure is the caller's, and the commit stays queued.
    async fn apply_group(
        &self,
        shard: i32,
        commit: i64,
        fence: i64,
        items: &[Item],
    ) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        if !self.writer.has_in_sync(&set_id).await {
            anyhow::bail!("no in-sync copy");
        }
        // An item parked at this commit is not sent again.
        let items = self.unparked(shard, commit, items).await;
        let held = !items.is_empty();
        let docs = self.cluster.config().entry_docs;
        let bytes = self.cluster.config().entry_bytes;
        let packed = pack_items(items, docs, bytes);
        let packs = if packed.is_empty() {
            vec![Vec::new()]
        } else {
            packed
        };
        let count = packs.len();
        let mut parked = false;
        for (index, pack) in packs.into_iter().enumerate() {
            let last = index + 1 == count;
            let empty = pack.is_empty();
            let tag = entry_tag(&pack);
            let keys: Vec<i64> = pack.iter().map(|item| item.key).collect();
            let body = shard_body(pack, commit, fence, last)?;
            match self.writer.write(&set_id, body, &tag).await {
                // A later version of an item that was parked is on the shard.
                Ok(_) => self.landed(shard, &set_id, &keys).await,
                Err(err) => {
                    // Only a body every copy refused is parked: a copy that
                    // is down, a lease that ended, an outcome unknown are not.
                    let refused = if empty {
                        None
                    } else {
                        crate::writer::body_refused(&err)
                    };
                    let Some(reason) = refused else {
                        return Err(err);
                    };
                    parked = true;
                    self.park(shard, &set_id, commit, &keys, &reason).await;
                    // The cursor was to ride on this pack: send it alone, so
                    // the shard is not `behind` for the commit.
                    if last {
                        let body = shard_body(Vec::new(), commit, fence, true)?;
                        let tag = entry_tag(&[]);
                        self.writer.write(&set_id, body, &tag).await?;
                    }
                }
            }
        }
        // A commit that carried items for this shard and parked none ends a
        // run of parks. One with nothing for the shard (only its cursor)
        // says nothing about the schema, and leaves the run as it is.
        if !parked && held {
            self.park_forgive(shard);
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
            let down = self.probes.lock().await.get(&node).copied() == Some(false)
                || self.node_down(&node).await;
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
        let tls_ca = self.cluster.config().tls_ca.clone();
        for (node, url) in urls {
            let tls_ca = tls_ca.clone();
            set.spawn(async move { (node, node_ready(&url, &tls_ca).await) });
        }
        while let Some(joined) = set.join_next().await {
            let Ok((node, ready)) = joined else {
                continue;
            };
            {
                let mut reach = self
                    .reach_since
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                if ready {
                    let now = std::time::Instant::now();
                    reach.entry(node.clone()).or_insert((now, now)).1 = now;
                } else {
                    reach.remove(&node);
                }
            }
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
        if self.writer.is_stopped() || self.writer.is_quorum_pending(set_id).await {
            return;
        }
        if let Some((_, _, shard)) = shard_set_parts(set_id) {
            if self.trimmed_behind(shard).await.unwrap_or(false) {
                // Live applies to this shard wait for the refill (H6). One
                // that is running now finishes first; the next tick retries.
                let apply = self.shard_apply(shard);
                let Ok(_applying) = apply.try_lock() else {
                    return;
                };
                match self.refill_trimmed(shard).await {
                    Ok(cursor) => self.prune_queue(shard, cursor).await,
                    Err(err) => eprintln!("surrealastic: refill trimmed {set_id}: {err:#}"),
                }
                return;
            }
            // A shard with parked bodies keeps its `parked` reason (M7, D6):
            // a copy that failed and was repaired lost it to its own.
            let parked = self
                .parked
                .lock()
                .await
                .get(&shard)
                .is_some_and(|list| !list.is_empty());
            if parked {
                let _ = self.writer.park_set(set_id, true).await;
            }
        }
        let copies = self.writer.copy_urls(set_id).await;
        // A copy `failed` as `divergent` whose repair loop is not running (it
        // ended on a failure, or the reason was written by another process)
        // is started again once its backoff ended (scale-audit M8). The reason
        // is read from Postgres, and only when a copy is `failed`.
        let failed: Vec<String> = {
            let mut failed = Vec::new();
            for (node, _) in &copies {
                if self.writer.copy_state(set_id, node).await.as_deref() == Some("failed") {
                    failed.push(node.clone());
                }
            }
            failed
        };
        let divergent: Vec<String> = if failed.is_empty() {
            Vec::new()
        } else {
            store::load_copies(self.cluster.pool(), set_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|copy| {
                    copy.state == "failed" && copy.reason.as_deref() == Some("divergent")
                })
                .map(|copy| copy.node_id)
                .collect()
        };
        for (node, _) in copies {
            let ready = self.probes.lock().await.get(&node).copied() == Some(true);
            if !ready || self.node_down(&node).await {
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
            // (recover.md steps 6 and 7), not retried on the timer. A copy
            // `failed` as `divergent` is rebuilt again by the timer once its
            // backoff ended (scale-audit M8); the other failures are not.
            if matches!(state.as_deref(), Some("refused") | Some("failed")) {
                if divergent.contains(&node)
                    && !self.writer.is_catching(set_id, &node).await
                    && !self.writer.in_backoff(set_id, &node).await
                {
                    self.writer.repair_divergent(set_id, &node).await;
                }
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

    /// The row check of review L3 on the commit set and each shard set.
    async fn verify_all(&self) {
        let db = self.db.lock().await.clone();
        let mut sets = vec![db.commit_set.clone()];
        for shard in 0..span(&db) {
            sets.push(shard_set_id(&db.db_id, db.epoch, shard));
        }
        for set_id in sets {
            if self.writer.is_quorum_pending(&set_id).await {
                continue;
            }
            if let Err(err) = self.writer.verify_rows(&set_id).await {
                eprintln!("surrealastic: row check {set_id}: {err:#}");
            }
        }
    }

    /// The position sweep, leaving out nodes the monitor calls `down`.
    async fn sweep(&self) -> anyhow::Result<usize> {
        let rows: Vec<String> = self
            .node_states
            .lock()
            .await
            .iter()
            .filter(|(_, state)| state.as_str() == "down")
            .map(|(node, _)| node.clone())
            .collect();
        let down: std::collections::HashSet<String> = rows
            .into_iter()
            .filter(|node| !self.reached_past_down(node))
            .collect();
        self.writer.sweep_positions_except(&down).await
    }

    /// Placement for every set of this layout (step 12).
    async fn place_all(&self) {
        let mut pool_cache: HashMap<String, (Vec<store::NodeRow>, Vec<crate::place::Member>, u64)> =
            HashMap::new();
        for set_id in self.all_sets().await {
            if let Err(err) = self.place_set(&set_id, &mut pool_cache).await {
                eprintln!("surrealastic: placement {set_id}: {err:#}");
            }
        }
    }

    /// Keep `set_id`'s copies on its rendezvous homes ([scale.md — replacement
    /// and join](../../docs/design/SemanticGraph/scale.md#replacement-and-join)).
    /// The wanted nodes are the homes, plus, for each home `down` past
    /// `REPL_REALLOCATE_DELAY_MS`, the next ranked node that is not `down` and
    /// in a zone the wanted nodes do not use. A wanted node without a copy gets
    /// a `joining` one, filled by catch-up from an in-sync copy (snapshot when
    /// the log is trimmed). A copy that is not wanted is removed only when
    /// every wanted node that is not a replaced home holds an `in_sync` copy;
    /// for a `draining` node (or any unwanted `in_sync` copy) that also
    /// requires at least `set.copies` non-replaced wanted copies `in_sync`
    /// (use `remove_node` to force a node out below `set.copies`).
    /// Two kinds go without waiting for that (scale-audit M20): a `joining`
    /// copy that is not wanted (it was never in an ack quorum, nothing depends
    /// on it, and `probe_set` keeps scheduling its fill), and a `removed`
    /// node's `joining`, `lagging` or `failed` copies (the node is gone; its
    /// `in_sync` copy still waits, as it may be a fill's only source).
    /// A copy `failed{refused_again}` (it refused the same body again after
    /// its rebuild) counts as absent once that delay passed since placement
    /// first saw it: its home gets no copy meanwhile and, like a replaced
    /// home, the next ranked node; the failed copy goes once that replacement
    /// is `in_sync`. With no such node, the copy stays and is rebuilt in place
    /// once its version matches an in-sync copy's again, at most once per
    /// delay (scale-audit M8).
    async fn place_set(
        &self,
        set_id: &str,
        pool_cache: &mut HashMap<String, (Vec<store::NodeRow>, Vec<crate::place::Member>, u64)>,
    ) -> anyhow::Result<()> {
        if self.writer.is_stopped() {
            return Ok(());
        }
        let pool = self.cluster.pool();
        let set = store::load_set(pool, set_id).await?;
        self.writer.refresh_policy(&set).await;
        let delay = self.cluster.config().reallocate_delay.as_secs_f64();
        if !pool_cache.contains_key(&set.pool) {
            let nodes = store::pool_nodes(pool, &set.pool).await?;
            let members: Vec<crate::place::Member> = nodes
                .iter()
                .map(|node| crate::place::Member {
                    node_id: node.node_id.clone(),
                    zone: node.zone.clone(),
                    weight: node.weight,
                    state: crate::place::NodeState::parse(&node.state),
                })
                .collect();
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for node in &nodes {
                node.node_id.hash(&mut hasher);
                node.zone.hash(&mut hasher);
                node.weight.hash(&mut hasher);
                node.state.hash(&mut hasher);
                (node.state == "down" && node.age >= delay).hash(&mut hasher);
            }
            let digest = hasher.finish();
            pool_cache.insert(set.pool.clone(), (nodes, members, digest));
        }
        let (nodes, members, digest) = &pool_cache[&set.pool];
        let cache_key = (set.copies, set.ack, *digest);
        // A `failed{refused_again}` copy being timed is looked at every pass.
        let timing = self.timing_refused_again(set_id);
        if !timing
            && self
                .place_cache
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .get(set_id)
                == Some(&cache_key)
        {
            return Ok(());
        }
        let row = |id: &str| nodes.iter().find(|node| node.node_id == id);
        let replaced =
            |id: &str| row(id).is_some_and(|node| node.state == "down" && node.age >= delay);
        let ranked = crate::place::ranking(set_id, members);
        let homes = crate::place::homes_from_ranking(set.copies.max(0) as u32, &ranked);
        let mut wanted = homes.clone();
        let mut zones: Vec<String> = homes
            .iter()
            .filter_map(|home| row(home).map(|node| node.zone.clone()))
            .collect();
        for home in &homes {
            if !replaced(home) {
                continue;
            }
            let next = ranked.iter().copied().find(|member| {
                !wanted.contains(&member.node_id)
                    && member.state != crate::place::NodeState::Down
                    && !zones.contains(&member.zone)
            });
            if let Some(next) = next {
                wanted.push(next.node_id.clone());
                zones.push(next.zone.clone());
            }
        }
        let mut copies = store::load_copies(pool, set_id).await?;
        let state_of = |id: &str| row(id).map(|node| node.state.as_str());
        let mut changed = false;
        // A removed node is gone: its `joining`, `lagging` and `failed` copies
        // go now, not once the set is ready (scale-audit M20). Before `absent`
        // is read, so no replacement is placed and no rebuild starts for a
        // node that is gone. Its `in_sync` copy waits for `ready` like any
        // other unwanted copy: it may be a fill's only source until then.
        let mut dropped = Vec::new();
        for copy in &copies {
            if state_of(&copy.node_id) == Some("removed")
                && matches!(copy.state.as_str(), "joining" | "lagging" | "failed")
            {
                if !self
                    .remove_copy_and_databases(set_id, &set, copy, nodes)
                    .await?
                {
                    break;
                }
                changed = true;
                dropped.push(copy.node_id.clone());
            }
        }
        copies.retain(|copy| !dropped.contains(&copy.node_id));
        let absent = self.refused_again_absent(set_id, &copies);
        // The absent copies no other node can replace: rebuilt where they are.
        let mut in_place = Vec::new();
        for home in &absent {
            let next = ranked.iter().copied().find(|member| {
                !wanted.contains(&member.node_id)
                    && member.state != crate::place::NodeState::Down
                    && !zones.contains(&member.zone)
            });
            match next {
                Some(next) => {
                    wanted.push(next.node_id.clone());
                    zones.push(next.zone.clone());
                }
                None => {
                    in_place.push(home.clone());
                    self.rebuild_refused_again(set_id, home).await;
                }
            }
        }
        for node in &wanted {
            // Nothing new is placed on an absent home while it is absent.
            if absent.contains(node) {
                continue;
            }
            if copies.iter().any(|copy| &copy.node_id == node) {
                continue;
            }
            let Some(url) = row(node).map(|node| node.url.clone()) else {
                continue;
            };
            if !store::add_joining_copy(
                pool,
                set_id,
                node,
                self.writer.lease_name(),
                self.writer.holder(),
                self.writer.fence(),
            )
            .await?
            {
                return Ok(());
            }
            changed = true;
            self.writer.add_copy(set_id, node, &url).await?;
            eprintln!("surrealastic: placement {set_id}: joining copy on {node}");
            let _ = self.writer.start_catch_up(set_id, node).await;
        }
        // A `joining` copy that is no longer wanted goes now, not once the set
        // is ready (scale-audit M20): it was never in an ack quorum and no
        // copy depends on it, while `probe_set` keeps scheduling its fill.
        let mut dropped = Vec::new();
        for copy in &copies {
            if copy.state == "joining" && !wanted.contains(&copy.node_id) {
                if !self
                    .remove_copy_and_databases(set_id, &set, copy, nodes)
                    .await?
                {
                    break;
                }
                changed = true;
                dropped.push(copy.node_id.clone());
            }
        }
        copies.retain(|copy| !dropped.contains(&copy.node_id));
        // A joining copy whose fill stopped (an error, a restart) is started again.
        let mut any_joining = false;
        for copy in &copies {
            if copy.state == "joining" {
                any_joining = true;
            }
            if copy.state == "joining"
                && wanted.contains(&copy.node_id)
                && !self.writer.is_catching(set_id, &copy.node_id).await
                && !self.writer.in_backoff(set_id, &copy.node_id).await
            {
                let _ = self.writer.start_catch_up(set_id, &copy.node_id).await;
            }
        }
        // `ack` follows the copies (scale-audit D14). A graph set raised from
        // one copy keeps `ack` 1 while its new copies join, so no write waits
        // for them; once a majority of the wanted copies that are neither a
        // replaced home nor absent are `in_sync`, `ack` rises to that
        // majority. Search sets ack on one copy and are never promoted.
        if set.pool == "graph" && set.ack < set.copies / 2 + 1 {
            let counted: Vec<String> = wanted
                .iter()
                .filter(|node| !replaced(node) && !absent.contains(node))
                .cloned()
                .collect();
            self.promote_ack(&set, &counted).await?;
        }
        let ready = wanted
            .iter()
            .filter(|node| !replaced(node) && !absent.contains(node))
            .all(|node| {
                copies
                    .iter()
                    .any(|copy| &copy.node_id == node && copy.state == "in_sync")
            });
        if !ready {
            self.place_cache
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .remove(set_id);
            return Ok(());
        }
        let target_copies = set.copies.max(0) as usize;
        let wanted_in_sync = wanted
            .iter()
            .filter(|node| !replaced(node) && !absent.contains(node))
            .filter(|node| {
                copies
                    .iter()
                    .any(|copy| &copy.node_id == *node && copy.state == "in_sync")
            })
            .count();
        let mut any_unwanted = false;
        for copy in &copies {
            // An absent copy rebuilt in place is not unwanted: it is the
            // set's copy on that home once its repair lands.
            if (wanted.contains(&copy.node_id) && !absent.contains(&copy.node_id))
                || in_place.contains(&copy.node_id)
            {
                continue;
            }
            let node_state = row(&copy.node_id).map(|node| node.state.as_str());
            if node_state != Some("removed")
                && (node_state == Some("draining") || copy.state == "in_sync")
                && wanted_in_sync < target_copies
            {
                eprintln!(
                    "surrealastic: placement {set_id}: keeping copy on {} ({}): only {wanted_in_sync} of {target_copies} wanted copies in_sync (too few zones to preserve copies; use remove_node to force)",
                    copy.node_id,
                    node_state.unwrap_or("unknown"),
                );
                continue;
            }
            any_unwanted = true;
            if !self
                .remove_copy_and_databases(set_id, &set, copy, nodes)
                .await?
            {
                return Ok(());
            }
            changed = true;
        }
        let mut cache = self
            .place_cache
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if !changed && !any_joining && !any_unwanted {
            cache.insert(set_id.to_string(), cache_key);
        } else {
            cache.remove(set_id);
        }
        Ok(())
    }

    /// Raise a graph set's `ack` to the majority of its copies once that many
    /// of `counted` (its wanted copies that are neither a replaced home nor
    /// absent) are `in_sync` (scale-audit D14). One statement: the count and
    /// the write are the same read, so a copy that leaves `in_sync` in between
    /// keeps `ack` where it was. The live set takes the new `ack` at once.
    async fn promote_ack(&self, set: &store::SetRow, counted: &[String]) -> anyhow::Result<()> {
        // A majority of `copies`: 1 of 1, 2 of 3 (`graph_ack` in venus-graph).
        let majority = set.copies / 2 + 1;
        let ack = sqlx::query_scalar::<_, i32>(
            "UPDATE repl_set SET ack = $3
              WHERE set_id = $1 AND pool = 'graph' AND copies = $2 AND ack < $3
                AND (SELECT count(*) FROM repl_copy c
                      WHERE c.set_id = $1 AND c.state = 'in_sync' AND c.node_id = ANY($4)) >= $3
              RETURNING ack",
        )
        .bind(&set.set_id)
        .bind(set.copies)
        .bind(majority)
        .bind(counted)
        .fetch_optional(self.cluster.pool())
        .await
        .context("promote graph ack")?;
        let Some(ack) = ack else {
            return Ok(());
        };
        eprintln!(
            "surrealastic: placement {}: ack {} -> {}: a majority of its copies is in_sync",
            set.set_id, set.ack, ack
        );
        self.writer
            .refresh_policy(&store::SetRow { ack, ..set.clone() })
            .await;
        Ok(())
    }

    /// Remove one copy placement no longer wants: its row (never the set's
    /// last one), the writer's copy (its lane ends), then — off the placement
    /// loop, holding `copy_build` and bounding dial/drop with `PROBE_DIAL`
    /// (C3, H16) — its databases on the node, only those built under fences
    /// <= this writer's fence. `false`: the lease moved, or the row is the
    /// set's last copy.
    async fn remove_copy_and_databases(
        &self,
        set_id: &str,
        set: &store::SetRow,
        copy: &store::CopyRow,
        nodes: &[store::NodeRow],
    ) -> anyhow::Result<bool> {
        let removed = store::remove_copy_row(
            self.cluster.pool(),
            set_id,
            &copy.node_id,
            self.writer.lease_name(),
            self.writer.holder(),
            self.writer.fence(),
        )
        .await?;
        if !removed {
            return Ok(false);
        }
        self.writer.remove_copy(set_id, &copy.node_id).await;
        eprintln!(
            "surrealastic: placement {set_id}: removed copy on {}",
            copy.node_id
        );
        // Drop databases off the placement loop. Only databases built under
        // fences <= this writer's fence are dropped.
        let cluster = self.cluster.clone();
        let stopped = self.writer.stopped_flag();
        let fence = self.writer.fence();
        let set_id = set_id.to_string();
        let node_id = copy.node_id.clone();
        let url = nodes
            .iter()
            .find(|node| node.node_id == copy.node_id)
            .map(|node| node.url.clone())
            .unwrap_or_else(|| copy.url.clone());
        let namespace = set.namespace.clone();
        let set_database = set.database.clone();
        let copy_database = copy.database.clone();
        tokio::spawn(async move {
            let _build = cluster.copy_build(&set_id, &node_id).await;
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let drop_copy_db = copy_database == set_database
                || crate::writer::built_fence(&set_database, &node_id, &copy_database)
                    .is_some_and(|f| f <= fence);
            if drop_copy_db {
                let _ = tokio::time::timeout(
                    PROBE_DIAL,
                    remove_database(&cluster, &node_id, &url, &namespace, &copy_database),
                )
                .await;
            }
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            let built = tokio::time::timeout(
                PROBE_DIAL,
                built_databases(&cluster, &node_id, &url, &namespace, &set_database),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
            for name in built {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                if crate::writer::built_fence(&set_database, &node_id, &name)
                    .is_some_and(|f| f <= fence)
                {
                    let _ = tokio::time::timeout(
                        PROBE_DIAL,
                        remove_database(&cluster, &node_id, &url, &namespace, &name),
                    )
                    .await;
                }
            }
        });
        Ok(true)
    }

    /// Whether placement times a `failed{refused_again}` copy of `set_id`.
    fn timing_refused_again(&self, set_id: &str) -> bool {
        self.refused_again_since
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .keys()
            .any(|(set, _)| set == set_id)
    }

    /// The copies of `set_id` `failed{refused_again}` for longer than
    /// `REPL_REALLOCATE_DELAY_MS` since placement first saw them so (scale-audit
    /// M8): they count as absent. Also forgets the copies of this set that are
    /// no longer `failed{refused_again}`.
    fn refused_again_absent(&self, set_id: &str, copies: &[store::CopyRow]) -> Vec<String> {
        let delay = self.cluster.config().reallocate_delay;
        let mut since = self
            .refused_again_since
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let refused_again: Vec<&str> = copies
            .iter()
            .filter(|copy| {
                copy.state == "failed" && copy.reason.as_deref() == Some(store::REFUSED_AGAIN)
            })
            .map(|copy| copy.node_id.as_str())
            .collect();
        // A copy that left `failed{refused_again}` starts over next time.
        since.retain(|(set, node), _| set != set_id || refused_again.contains(&node.as_str()));
        let mut absent = Vec::new();
        for copy in copies
            .iter()
            .filter(|copy| refused_again.contains(&copy.node_id.as_str()))
        {
            let at = *since
                .entry((set_id.to_string(), copy.node_id.clone()))
                .or_insert_with(std::time::Instant::now);
            if at.elapsed() >= delay {
                absent.push(copy.node_id.clone());
            }
        }
        absent
    }

    /// Rebuild a `failed{refused_again}` copy in place: no other node takes a
    /// copy of its set. Runs once the copy's version matches an in-sync copy's
    /// again, and at most once per delay (scale-audit M8).
    async fn rebuild_refused_again(&self, set_id: &str, node: &str) {
        if self.writer.is_catching(set_id, node).await {
            return;
        }
        self.refused_again_since
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(
                (set_id.to_string(), node.to_string()),
                std::time::Instant::now(),
            );
        self.writer.repair_refused_again(set_id, node);
    }

    /// The monitor wrote `down` for this node.
    async fn node_down(&self, node: &str) -> bool {
        if self.node_states.lock().await.get(node).map(String::as_str) != Some("down") {
            return false;
        }
        !self.reached_past_down(node)
    }

    /// This process's probe has reached `node` for `REPL_DOWN_MS` in a row
    /// since its row turned `down`. Reach from before the row changed does
    /// not count: a fresh `down` holds for at least `REPL_DOWN_MS`.
    fn reached_past_down(&self, node: &str) -> bool {
        let down = self.cluster.config().down;
        let Some((reached, last)) = self
            .reach_since
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(node)
            .copied()
        else {
            return false;
        };
        // The last reach must be from the current probe cadence, not from a
        // round long ago: the node may have stopped answering since.
        let fresh = (self.cluster.config().probe * 2).max(Duration::from_secs(2));
        if last.elapsed() > fresh {
            return false;
        }
        let marked = self
            .down_since
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(node)
            .copied();
        let from = marked.map_or(reached, |marked| marked.max(reached));
        from.elapsed() >= down
    }

    /// Hand the writer the nodes it must not send to: `down` in the row,
    /// unless this process has reached the node past `REPL_DOWN_MS` (M6).
    async fn publish_down(&self) {
        let rows: Vec<String> = self
            .node_states
            .lock()
            .await
            .iter()
            .filter(|(_, state)| state.as_str() == "down")
            .map(|(node, _)| node.clone())
            .collect();
        let down = rows
            .into_iter()
            .filter(|node| !self.reached_past_down(node))
            .collect();
        self.writer.set_down_nodes(down);
    }

    /// Every set this layout writes: the commit set, then each shard.
    async fn all_sets(&self) -> Vec<String> {
        let db = self.db.lock().await.clone();
        let mut sets = vec![db.commit_set.clone()];
        for shard in 0..span(&db) {
            sets.push(shard_set_id(&db.db_id, db.epoch, shard));
        }
        sets
    }

    /// Read `repl_node` and react to what changed (step 11). `down`: that
    /// node's copies are `lagging` and leave the live stream, and the
    /// replacement delay starts. Back to `up`: one probe round now, which
    /// catches its lagging copies up.
    async fn reload_nodes(&self) {
        let Ok(nodes) = store::load_node_ages(self.cluster.pool()).await else {
            return;
        };
        self.apply_nodes(&nodes, std::time::Instant::now(), true)
            .await;
    }

    /// React to `repl_node` rows read at `read_at` (see `reload_nodes`).
    async fn apply_nodes(
        &self,
        nodes: &[(String, String, f64)],
        read_at: std::time::Instant,
        map_changed: bool,
    ) {
        let mut went_down = Vec::new();
        let mut came_back = false;
        let mut nodes_changed = false;
        {
            let mut states = self.node_states.lock().await;
            let mut since = self
                .down_since
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let prev_len = states.len();
            for (node, state, age) in nodes {
                let (node, state) = (node.clone(), state.clone());
                if state == "down" {
                    // `state_at` is the time of the change (M4).
                    let age = Duration::from_secs_f64(age.max(0.0));
                    since.insert(node.clone(), read_at.checked_sub(age).unwrap_or(read_at));
                } else {
                    since.remove(&node);
                }
                let before = states.insert(node.clone(), state.clone());
                if before.as_deref() == Some(state.as_str()) {
                    continue;
                }
                nodes_changed = true;
                if state == "down" {
                    went_down.push(node);
                } else if state == "up" && before.is_some() {
                    came_back = true;
                }
            }
            if states.len() != prev_len || nodes.len() != states.len() {
                nodes_changed = true;
            }
        }
        self.publish_down().await;
        if map_changed {
            self.place_cache
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clear();
        }
        if nodes_changed || map_changed {
            self.place_kick.notify_one();
        }
        if !went_down.is_empty() {
            for set_id in self.all_sets().await {
                let homes = self.writer.copy_nodes(&set_id).await;
                for node in &went_down {
                    if homes.contains(node) && self.node_down(node).await {
                        self.mark_down(&set_id, node).await;
                    }
                }
            }
        }
        if came_back {
            // The probe task runs the round (M3).
            self.kick.notify_one();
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
        #[cfg(feature = "fault")]
        {
            while self.probe_held.load(Ordering::Relaxed) {
                self.probe_waiting.store(true, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            self.probe_waiting.store(false, Ordering::Relaxed);
        }
        self.probe_urls(self.all_copy_urls().await).await;
        // A node this probe has reached past `REPL_DOWN_MS` leaves the
        // writer's `down` set even if its row still says `down` (M6).
        self.publish_down().await;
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
        // The set row comes from memory, loaded at open, and the copies from
        // the writer's memory, which placement updates (step 12). A read does
        // not touch Postgres or open a TCP probe.
        let Some((set, _)) = self.homes.get(&set_id) else {
            return Err(format!("unknown set {set_id}"));
        };
        let homes = self.writer.copy_urls(&set_id).await;
        let script = match min_commit {
            Some(min) => format!(
                "LET $n = (SELECT VALUE commit FROM _layout:cursor)[0] ?? 0; IF type::int($n) < {min} {{ THROW \"behind\"; }}; {query}"
            ),
            None => query.to_string(),
        };
        let wait = self.cluster.config().shard_timeout;
        // No in-sync copy reads as `behind`; an in-sync copy that does not
        // answer within the shard timeout reads as `timeout` and fails over.
        let mut why = "behind".to_string();
        for (node, url) in &homes {
            if self.writer.copy_state(&set_id, node).await.as_deref() != Some("in_sync") {
                continue;
            }
            let read = async {
                let conn = self.cluster.maint_conn(node, url).await?;
                let database = self
                    .writer
                    .copy_database(&set_id, node)
                    .await
                    .unwrap_or_else(|| set.database.clone());
                // `query_json_last` surfaces the `behind` throw; `query_json`
                // skips a statement that fails and returns the rows after it.
                crate::link::query_json_last(&conn, &set.namespace, &database, &script).await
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
            if !node_ready(&copy.url, &self.cluster.config().tls_ca).await {
                continue;
            }
            // A maintenance read, on its own connection (review L7).
            for _ in 0..2 {
                if let Ok(value) = self
                    .cluster
                    .maint_json(
                        &copy.node_id,
                        &copy.url,
                        &set.namespace,
                        &copy.database,
                        "SELECT commit FROM _layout:cursor;",
                    )
                    .await
                {
                    if let Some(n) = json_i64(&value, "commit") {
                        best = best.max(n);
                    }
                    break;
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
            if !node_ready(&copy.url, &self.cluster.config().tls_ca).await {
                continue;
            }
            // A maintenance read on its own connection: a slow node costs
            // this read, not the socket its live writes use (review L7).
            let Ok(value) = self
                .cluster
                .maint_json(
                    &copy.node_id,
                    &copy.url,
                    &set.namespace,
                    &copy.database,
                    "SELECT commit FROM _layout:cursor;",
                )
                .await
            else {
                continue;
            };
            let n = json_i64(&value, "commit").unwrap_or(0);
            best = Some(best.unwrap_or(0).max(n));
        }
        Ok(best)
    }

    /// This shard's next commit is not in the retained queue (`_layout_commit`).
    /// A writer that has not trimmed does no I/O here: probing a paused copy
    /// to discover that the log still starts at 1 must not touch its socket.
    async fn trimmed_behind(&self, shard: i32) -> anyhow::Result<bool> {
        let db = self.db.lock().await.clone();
        let trimmed = self.writer.commit_trimmed_to(&db.commit_set).await;
        if trimmed <= 0 {
            return Ok(false);
        }
        let head = self.writer.head(&db.commit_set).await;
        let Some(cursor) = self.cursor_answered(shard).await? else {
            return Ok(false);
        };
        Ok(cursor < head && cursor < trimmed)
    }

    /// Oldest commit the shards' queue still holds. Memory from this writer's
    /// retain, otherwise the first `_layout_commit` row on an answering copy.
    /// `_repl_log` is the graph copies' log and is trimmed by another floor
    /// (review H4): a shard is past the log only when `_layout_commit` is.
    async fn oldest_commit(&self, commit_set: &str) -> anyhow::Result<CommitLog> {
        let head = self.writer.head(commit_set).await;
        let trimmed = self.writer.commit_trimmed_to(commit_set).await;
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
            if !node_ready(&copy.url, &self.cluster.config().tls_ca).await {
                continue;
            }
            // A maintenance read on its own connection (review L7).
            let Ok(value) = self
                .cluster
                .maint_json(
                    &copy.node_id,
                    &copy.url,
                    &set.namespace,
                    &copy.database,
                    // A key range from the first commit: the oldest row
                    // without a table scan.
                    "SELECT VALUE id FROM _layout_commit:1.. LIMIT 1;",
                )
                .await
            else {
                continue;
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
        if self.writer.commit_trimmed_to(&db.commit_set).await > 0 {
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
    /// The caller holds this shard's apply lock. Returns the cursor every
    /// refilled copy reached.
    async fn refill_trimmed(&self, shard: i32) -> anyhow::Result<i64> {
        let _refilling = self.begin_refill(shard);
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let copies = self.cluster.copies(&set_id).await?;
        let mut live = Vec::new();
        for copy in &copies {
            if node_ready(&copy.url, &self.cluster.config().tls_ca).await {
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
        let mut reached = i64::MAX;
        for node in &live {
            match self.refill_one(&set_id, node).await {
                Ok(cursor) => reached = reached.min(cursor),
                Err(err) => {
                    failed = Some(err);
                    break;
                }
            }
        }
        if let Some(err) = failed {
            for node in &live {
                self.writer.set_catching(&set_id, node, false).await;
            }
            return Err(err);
        }
        Ok(reached)
    }

    /// Fill every copy of an empty shard from the commit set. Each copy is built
    /// in its second database and all of them switch in one lease-fenced
    /// Postgres update, so readers see the old databases until the whole shard
    /// is filled. A copy that fails to build drops every second database and
    /// leaves the live ones as they were. Live applies to this shard wait for
    /// the refill: a write queues its commit, and the pump applies the ones
    /// the fill did not cover (review H6).
    async fn refill(&self, shard: i32) -> anyhow::Result<()> {
        let _refilling = self.begin_refill(shard);
        let apply = self.shard_apply(shard);
        let _applying = apply.lock().await;
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let commit = store::load_set(self.cluster.pool(), &db.commit_set).await?;
        let source = self.commit_source(&commit, Duration::ZERO).await?;
        let l0 = source.applied;
        let _pin = self.writer.pin_log(&db.commit_set, l0 + 1);
        #[cfg(feature = "fault")]
        {
            while self.refill_held.load(Ordering::Relaxed) {
                self.refill_waiting.store(true, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            self.refill_waiting.store(false, Ordering::Relaxed);
        }
        ensure_one(&self.cluster, &set_id, false, self.owner.as_ref()).await?;
        refuse_filled(&self.cluster, &set_id).await?;
        let set = store::load_set(self.cluster.pool(), &set_id).await?;
        let copies = self.cluster.copies(&set_id).await?;
        // The probe and catch-up stay off these copies while they are built:
        // a snapshot would pick the same second database name.
        for copy in &copies {
            self.writer.set_catching(&set_id, &copy.node_id, true).await;
        }
        let filled = async {
            // The shard position first: every entry at or below it follows a
            // commit the fill then reads (H6).
            let (applied, applied_fence) = self.writer.head_fence(&set_id).await;
            let fill = self.read_fill(&db, source, shard).await?;
            let fence = self.writer.fence();
            let mut built = Vec::new();
            for copy in &copies {
                match self
                    .build_copy(&set, copy, &fill, applied, applied_fence, fence)
                    .await
                {
                    Ok(one) => built.push(one),
                    Err(err) => {
                        for one in &built {
                            let _ =
                                crate::writer::drop_database(&one.conn, &set.namespace, &one.built)
                                    .await;
                        }
                        return Err(err);
                    }
                }
            }
            self.switch_built(&set, built, applied, applied_fence, fence)
                .await?;
            anyhow::Ok(fill.cursor())
        };
        match filled.await {
            Ok(cursor) => {
                self.note_cursor(shard, cursor).await;
                self.prune_queue(shard, cursor).await;
                // Every item landed: the operator's repair. What was parked
                // is parked no more, and the set is not `parked` any longer
                // (scale-audit M7, D6), after a restart too. A refill that
                // parked again keeps what it recorded.
                let empty = self
                    .parked
                    .lock()
                    .await
                    .get(&shard)
                    .is_none_or(|list| list.is_empty());
                if empty {
                    self.unpark(shard, &set_id).await;
                }
                Ok(())
            }
            Err(err) => {
                for copy in &copies {
                    self.writer
                        .set_catching(&set_id, &copy.node_id, false)
                        .await;
                }
                Err(err)
            }
        }
    }

    /// One shard copy, built in its second database from `_layout_item` and
    /// `_layout_commit` and switched in under the lease fence. Its other
    /// copy's `_repl_log` is not read, and that copy's `applied_lsn` is not moved.
    /// Returns the shard cursor the fill reached.
    ///
    /// It does not take the shard apply lock: the writer calls it from inside
    /// a live apply (a `divergent` reply, a refused repair, an unseen admit).
    /// The shard position is read before the commit tail, so every entry at
    /// or below it belongs to a commit the fill holds. Entries issued after it
    /// reach this copy through catch-up from the other copy's log (H6).
    async fn refill_one(&self, set_id: &str, node: &str) -> anyhow::Result<i64> {
        let db = self.db.lock().await.clone();
        let Some((db_id, _, shard)) = shard_set_parts(set_id) else {
            anyhow::bail!("{set_id} is not a shard");
        };
        if db_id != db.db_id {
            anyhow::bail!("{set_id} is another layout");
        }
        let commit = store::load_set(self.cluster.pool(), &db.commit_set).await?;
        let source = self.commit_source(&commit, Duration::ZERO).await?;
        let l0 = source.applied;
        // The fill reads `_layout_commit` after `L0`: retention keeps it (M5).
        let _pin = self.writer.pin_log(&db.commit_set, l0 + 1);
        let set = store::load_set(self.cluster.pool(), set_id).await?;
        let copies = self.cluster.copies(set_id).await?;
        let target = copies
            .iter()
            .find(|copy| copy.node_id == node)
            .context("shard copy")?;
        let (applied, applied_fence) = self.writer.head_fence(set_id).await;
        let fill = self.read_fill(&db, source, shard).await?;
        let fence = self.writer.fence();
        let built = self
            .build_copy(&set, target, &fill, applied, applied_fence, fence)
            .await?;
        self.switch_built(&set, vec![built], applied, applied_fence, fence)
            .await?;
        self.note_cursor(shard, fill.cursor()).await;
        Ok(fill.cursor())
    }

    /// The commit copy this writer's refills and replays read (review H5).
    /// Each in-sync copy at the head gets `PROBE_DIAL` to dial and the same to
    /// answer its state; the passes repeat every 50 ms until `wait` passed, so
    /// `Duration::ZERO` is one pass. At open the wait is `wait_through`'s: a
    /// copy whose socket gate is busy for one pass answers a later one
    /// (scale-audit M10). With no copy at the head it fails at once: nothing
    /// changes the writer's copies before the open's tasks run.
    async fn commit_source(
        &self,
        commit: &store::SetRow,
        wait: Duration,
    ) -> anyhow::Result<CommitSource> {
        let deadline = Instant::now() + wait;
        loop {
            let copies = self.writer.copies_at_head(&commit.set_id).await;
            let none = copies.is_empty();
            for (node, url, database) in copies {
                // Test hook: a copy too busy to answer its state read (M10).
                #[cfg(feature = "fault")]
                if source_held(&node) {
                    continue;
                }
                let Ok(Ok(conn)) =
                    tokio::time::timeout(PROBE_DIAL, self.cluster.maint_conn(&node, &url)).await
                else {
                    continue;
                };
                let Ok(Ok((applied, fence))) = tokio::time::timeout(
                    PROBE_DIAL,
                    crate::link::state_of(&conn, &commit.namespace, &database),
                )
                .await
                else {
                    continue;
                };
                return Ok(CommitSource {
                    node,
                    url,
                    namespace: commit.namespace.clone(),
                    database,
                    applied,
                    fence,
                });
            }
            if none || Instant::now() >= deadline {
                anyhow::bail!(
                    "{}: no in-sync commit copy at the head answers",
                    commit.set_id
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// What a refill of `shard` writes: the item table as of `L0`, read page
    /// by page while each copy is built (review L5), and the commits after
    /// `L0` through the writer's head, as shard bodies.
    async fn read_fill(
        &self,
        db: &LayoutRow,
        mut source: CommitSource,
        shard: i32,
    ) -> anyhow::Result<Fill> {
        let (l0, l0_fence) = (source.applied, source.fence);
        let head = self.writer.head(&db.commit_set).await;
        // The tail comes from the same copy as `L0` and the items (H5).
        source.wait_through(&self.cluster, head).await?;
        let mut tail = Vec::new();
        if head > l0 {
            let later = read_commits(&self.cluster, &source, log_tail_start(l0), head).await?;
            for (commit_lsn, (fence, committed)) in later {
                let mut group = Vec::new();
                for item in committed {
                    if shards_for(item.key, db.shard_count, db.shard_count_next)?.contains(&shard) {
                        group.push(item);
                    }
                }
                tail.push(TailCommit {
                    lsn: commit_lsn,
                    fence,
                    items: group,
                });
            }
        }
        Ok(Fill {
            l0,
            l0_fence,
            head,
            source,
            shard,
            shard_count: db.shard_count,
            shard_count_next: db.shard_count_next,
            tail,
        })
    }

    /// `items` of a refill as one body on the copy being built, at
    /// `(commit, fence)`, with the cursor when `cursor`. A body the engine
    /// refuses is written again one item at a time, and each item it still
    /// refuses is parked and skipped (scale-audit M7, D6): the refill
    /// completes and lacks only what the schema rejects. `commits` names the
    /// commit each item was written at, for the record; the tail is its own.
    #[allow(clippy::too_many_arguments)]
    async fn fill_body(
        &self,
        conn: &crate::link::Conn,
        namespace: &str,
        built: &str,
        shard: i32,
        set_id: &str,
        items: &[Item],
        at: (i64, i64, bool),
        commits: &HashMap<i64, i64>,
    ) -> anyhow::Result<()> {
        let (commit, fence, cursor) = at;
        match run_filled(conn, namespace, built, items, commit, fence, cursor).await {
            Ok(()) => {
                // Every item of the pack is on the shard: none is parked.
                let keys: Vec<i64> = items.iter().map(|item| item.key).collect();
                self.landed(shard, set_id, &keys).await;
                return Ok(());
            }
            // A refill is not the writer: only the engine refusing the body
            // itself is a park. A connection that dropped fails the copy.
            Err(err) if crate::link::body_refusal(&err).is_none() => return Err(err),
            Err(_) => {}
        }
        // The engine refused the pack: one body per item names the ones it refuses.
        for item in items {
            match run_filled(
                conn,
                namespace,
                built,
                std::slice::from_ref(item),
                commit,
                fence,
                false,
            )
            .await
            {
                Ok(()) => self.landed(shard, set_id, &[item.key]).await,
                Err(err) => {
                    let Some(reason) = crate::link::body_refusal(&err) else {
                        return Err(err);
                    };
                    let at = commits.get(&item.key).copied().unwrap_or(commit);
                    self.park(shard, set_id, at, &[item.key], &reason).await;
                }
            }
        }
        // The cursor was to ride on the refused body: it goes alone.
        if cursor {
            run_filled(conn, namespace, built, &[], commit, fence, true).await?;
        }
        Ok(())
    }

    /// Recreate `target`'s second database and write `fill` into it, ending at
    /// the shard position `(applied, applied_fence)` with a `base` checkpoint
    /// there. The live database is not touched. On error the second database
    /// is dropped.
    async fn build_copy(
        &self,
        set: &store::SetRow,
        target: &store::CopyRow,
        fill: &Fill,
        applied: i64,
        applied_fence: i64,
        fence: i64,
    ) -> anyhow::Result<BuiltCopy> {
        // No other rebuild of this copy runs in this process until this one
        // has switched (review: two rebuilds of one copy). The name it serves
        // is read under that lock: `target` may be from before another
        // rebuild switched it. The previous database is removed later, and
        // that removal takes the lock again to re-read the name.
        let build = self.cluster.copy_build(&set.set_id, &target.node_id).await;
        // A build slot on the node, after the copy lock and only while this
        // copy is filled: a refill of the next copy locks it without holding
        // this slot (review M8).
        let _slot = self.cluster.build_slot(&target.node_id).await;
        let conn = self
            .cluster
            .maint_conn(&target.node_id, &target.url)
            .await?;
        let current = self
            .cluster
            .copies(&set.set_id)
            .await?
            .into_iter()
            .find(|copy| copy.node_id == target.node_id)
            .map(|copy| copy.database)
            .context("shard copy")?;
        let built = crate::writer::built_database(&set.database, &target.node_id, &current, fence);
        crate::writer::sweep_built(
            &conn,
            &set.namespace,
            &set.database,
            &target.node_id,
            &current,
            fence,
        )
        .await;
        let ns = crate::guard::quote_ident(&set.namespace)?;
        let built_ident = crate::guard::quote_ident(&built)?;
        crate::link::exec(
            &conn,
            &format!("USE NS {ns}; REMOVE DATABASE IF EXISTS {built_ident}; DEFINE DATABASE {built_ident};"),
        )
        .await
        .context("refill empty")?;
        self.cluster.note_refill();
        let written = async {
            crate::link::ensure(&conn, &set.namespace, &built).await?;
            let schema = self.writer.schema_of(&set.set_id).await;
            let extra = join_schema(&schema);
            if !extra.trim().is_empty() {
                crate::link::raw(&conn, &set.namespace, &built, &extra)
                    .await
                    .context("refill schema")?;
            }
            // One key page of `_layout_item` at a time, in two reads: the ids
            // of the page, then the bodies of the keys this shard holds among
            // them, by key. The bodies are packed and written before the next
            // page is read, so a refill never holds the item table (review
            // L5), and it does not pull the other shards' bodies over the
            // socket (review L14). The cursor is set to `L0` once every page
            // has landed, then the tail after `L0`.
            let docs = self.cluster.config().entry_docs;
            let bytes = self.cluster.config().entry_bytes;
            let mut pages = ItemPages::open(&self.cluster, &fill.source).await?;
            while let Some(keys) = pages.next().await? {
                let mut held = Vec::with_capacity(keys.len());
                for key in keys {
                    if fill.holds(key)? {
                        held.push(key);
                    }
                }
                if held.is_empty() {
                    continue;
                }
                let page = pages.bodies(&held).await?;
                // The commit each item was written at: what a park records.
                let commits: HashMap<i64, i64> =
                    page.iter().map(|row| (row.key, row.commit)).collect();
                let items: Vec<Item> = page.into_iter().map(StoredItem::into_item).collect();
                #[cfg(feature = "fault")]
                self.cluster.note_refill_page(items.len());
                for pack in pack_items(items, docs, bytes) {
                    self.fill_body(
                        &conn,
                        &set.namespace,
                        &built,
                        fill.shard,
                        &set.set_id,
                        &pack,
                        (fill.l0, fill.l0_fence, false),
                        &commits,
                    )
                    .await?;
                }
            }
            let cursor = shard_body(Vec::new(), fill.l0, fill.l0_fence, true)?;
            crate::link::run_body(&conn, &set.namespace, &built, &cursor).await?;
            for tail in &fill.tail {
                self.fill_body(
                    &conn,
                    &set.namespace,
                    &built,
                    fill.shard,
                    &set.set_id,
                    &tail.items,
                    (tail.lsn, tail.fence, true),
                    &HashMap::new(),
                )
                .await?;
            }
            // The checkpoint is the alignment lsn, so the next claim can see this
            // copy share history with the reference there. The body is empty: the
            // rows were written above, and catch-up does not replay this tag.
            let checkpoint = if applied > 0 {
                format!(
                    "UPSERT _repl_log:{applied} CONTENT {{ fence: {applied_fence}, tag: '{}', body: {{ }}, at: time::now() }};",
                    crate::writer::BASE_TAG
                )
            } else {
                String::new()
            };
            crate::link::raw(
                &conn,
                &set.namespace,
                &built,
                &format!(
                    "{checkpoint} UPSERT _repl:state SET applied_lsn = {applied}, applied_fence = {applied_fence}, fence = {fence};"
                ),
            )
            .await
            .context("refill position")?;
            anyhow::Ok(())
        };
        if let Err(err) = written.await {
            let _ = crate::writer::drop_database(&conn, &set.namespace, &built).await;
            return Err(err);
        }
        Ok(BuiltCopy {
            node: target.node_id.clone(),
            url: target.url.clone(),
            conn,
            current,
            built,
            _build: build,
        })
    }

    /// Switch every built copy in one lease-fenced Postgres update, then point
    /// the lanes at the new databases and mark the copies `in_sync` at
    /// `applied`. A lost lease drops every built database. The previous
    /// databases go one `map_reload` interval later, so a router whose cached
    /// map still names one finds it (scale-audit M14); a removal that fails is
    /// left for the next build of that copy, which removes the same name first.
    async fn switch_built(
        &self,
        set: &store::SetRow,
        built: Vec<BuiltCopy>,
        applied: i64,
        applied_fence: i64,
        fence: i64,
    ) -> anyhow::Result<()> {
        #[cfg(feature = "fault")]
        self.cluster.switch_hold_point().await;
        let targets: Vec<(String, String)> = built
            .iter()
            .map(|one| (one.node.clone(), one.built.clone()))
            .collect();
        // An error here may hide a commit: the built databases stay, and the
        // next build of each copy removes its name first.
        let switched = store::switch_copy_databases(
            self.cluster.pool(),
            &set.set_id,
            &targets,
            self.writer.holder(),
            fence,
        )
        .await
        .context("refill switch")?;
        if !switched {
            for one in &built {
                let _ = crate::writer::drop_database(&one.conn, &set.namespace, &one.built).await;
            }
            anyhow::bail!("fenced");
        }
        for one in &built {
            #[cfg(feature = "fault")]
            self.cluster
                .clear_rejected_entry(&crate::writer::copy_slot(&set.set_id, &one.node));
            self.writer
                .retarget(&set.set_id, &one.node, &one.built)
                .await;
            let behind = self
                .writer
                .align_copy(&set.set_id, &one.node, applied, applied_fence)
                .await;
            // Entries were issued while this copy was built. They are on the
            // other copy's log, not in the fill.
            if behind {
                if let Err(err) = self.writer.start_catch_up(&set.set_id, &one.node).await {
                    eprintln!(
                        "surrealastic: catch up refilled {} on {}: {err:#}",
                        set.set_id, one.node
                    );
                }
            }
        }
        for one in &built {
            if one.current != one.built {
                crate::writer::drop_previous_later(
                    &self.cluster,
                    &set.set_id,
                    &one.node,
                    &one.url,
                    &set.namespace,
                    &one.current,
                );
            }
        }
        Ok(())
    }

    /// Refill each copy of `shard` whose cursor names a commit the commit set
    /// does not hold: past the head (a tip the claim discarded), or the same
    /// lsn under another fence (reissued by a later writer). Its rows include
    /// that commit's projection, which the commit set never had (review H5,
    /// D5). A cursor with no fence (written before fences were stored), or
    /// whose commit has left the commit set's log, is not judged.
    async fn refill_stale_cursors(&self, shard: i32, source: &CommitSource, head: i64) {
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let Ok(set) = store::load_set(self.cluster.pool(), &set_id).await else {
            return;
        };
        let Ok(copies) = self.cluster.copies(&set_id).await else {
            return;
        };
        for copy in copies {
            let Ok(value) = self
                .cluster
                .maint_json(
                    &copy.node_id,
                    &copy.url,
                    &set.namespace,
                    &copy.database,
                    "SELECT commit, fence FROM _layout:cursor;",
                )
                .await
            else {
                continue;
            };
            let commit = json_i64(&value, "commit").unwrap_or(0);
            let fence = json_i64(&value, "fence").unwrap_or(0);
            if commit <= 0 {
                continue;
            }
            let stale = commit > head
                || (fence > 0
                    && source
                        .fence_of(&self.cluster, commit)
                        .await
                        .is_some_and(|held| held != fence));
            if !stale {
                continue;
            }
            eprintln!(
                "surrealastic: {set_id} on {}: cursor ({commit}, {fence}) is not a commit of the commit set (head {head}); refilling",
                copy.node_id
            );
            if let Err(err) = self.refill_one(&set_id, &copy.node_id).await {
                eprintln!("surrealastic: refill {set_id} {}: {err:#}", copy.node_id);
            }
        }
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
        let _pin = self.writer.pin_log(&db.commit_set, cursor + 1);
        let mut source = self.commit_source(&commit, Duration::ZERO).await?;
        source.wait_through(&self.cluster, head).await?;
        let commits = read_commits(&self.cluster, &source, cursor + 1, head).await?;
        let set = store::load_set(self.cluster.pool(), set_id).await?;
        let copies = self.cluster.copies(set_id).await?;
        for (commit_lsn, (commit_fence, items)) in commits {
            let mut mine = Vec::new();
            for item in items {
                if shards_for(item.key, db.shard_count, db.shard_count_next)?.contains(&shard) {
                    mine.push(item);
                }
            }
            // Straight onto the copies that answer. This runs from a catch-up
            // lane, so it cannot queue a guarded write back onto that lane,
            // and it does not invent a `_repl_log` row or move `applied_lsn`.
            // Each copy takes only the commits after its own cursor: `cursor`
            // above is the highest across copies, read before this loop, and a
            // refill may have switched a copy to a newer database since.
            let body = replay_body(
                self.writer.fence(),
                commit_lsn,
                shard_body(mine, commit_lsn, commit_fence, true)?,
            )?;
            let mut took = false;
            for copy in &copies {
                // A `refused` or `failed` copy is owned by its repair (a
                // refill): rows written here would move without its log (M11).
                if crate::writer::refused_or_failed(&copy.state)
                    || self
                        .writer
                        .copy_state(set_id, &copy.node_id)
                        .await
                        .is_some_and(|state| crate::writer::refused_or_failed(&state))
                {
                    continue;
                }
                let Ok(Ok(conn)) = tokio::time::timeout(
                    PROBE_DIAL,
                    self.cluster.maint_conn(&copy.node_id, &copy.url),
                )
                .await
                else {
                    continue;
                };
                match crate::link::run_body(&conn, &set.namespace, &copy.database, &body).await {
                    Ok(_) => took = true,
                    Err(err) if format!("{err:#}").contains(PAST_CURSOR) => took = true,
                    Err(_) => {}
                }
            }
            if !took {
                anyhow::bail!("no copy took the commit");
            }
            self.note_cursor(shard, commit_lsn).await;
        }
        Ok(())
    }

    /// `shard`'s part of the queue: its commits after its cursor through
    /// `head`, read from `source`, then replayed onto the copies that answer.
    /// The caller holds this shard's apply lock. A commit the queue already
    /// holds (a live write queued while the queue was unbuilt) is not added
    /// again, and the rebuilt commits go before it: they are older
    /// (scale-audit M10).
    async fn rebuild_shard(
        &self,
        shard: i32,
        source: &CommitSource,
        head: i64,
    ) -> anyhow::Result<()> {
        let db = self.db.lock().await.clone();
        // A copy whose cursor names a commit this commit set does not hold
        // applied a commit a later writer discarded (review H5, D5).
        self.refill_stale_cursors(shard, source, head).await;
        if self.trimmed_behind(shard).await? || self.inherited_trim(shard).await? {
            self.refill_trimmed(shard).await?;
            return Ok(());
        }
        // Known from here on: `_layout_commit` keeps what this shard still
        // needs (review H4).
        let cursor = self.cursor(shard).await.unwrap_or(0);
        self.note_cursor(shard, cursor).await;
        if cursor >= head {
            return Ok(());
        }
        let commits = read_commits(&self.cluster, source, cursor + 1, head).await?;
        let mut queue = self.queue.lock().await;
        let held: Vec<i64> = queue
            .get(&shard)
            .map(|list| list.iter().map(|pending| pending.commit).collect())
            .unwrap_or_default();
        let mut rebuilt = Vec::new();
        for (commit_lsn, (fence, items)) in commits {
            if held.contains(&commit_lsn) {
                continue;
            }
            let mut mine = Vec::new();
            for item in items {
                if shards_for(item.key, db.shard_count, db.shard_count_next)?.contains(&shard) {
                    mine.push(item);
                }
            }
            rebuilt.push(Pending {
                commit: commit_lsn,
                fence,
                items: mine,
            });
        }
        if !rebuilt.is_empty() {
            rebuilt.extend(queue.remove(&shard).unwrap_or_default());
            queue.insert(shard, rebuilt);
        }
        drop(queue);
        // The copy that acked may be gone. Apply the tail onto the copies that
        // answer now; the queue still covers a copy that comes back later.
        // When no copy answers (the search pool is down), the open goes on:
        // the queue holds the commits for the pump (review M3).
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        match self.replay_tail(&set_id).await {
            // The replay reached the head: a copy the epoch flip opened as
            // `joining` is `in_sync` (scale-audit L6).
            Ok(()) => self.opened_copies_in_sync(shard).await,
            Err(err) => eprintln!("surrealastic: replay {set_id} for the queue: {err:#}"),
        }
        Ok(())
    }

    /// The queue rebuild found `shard` at the head — nothing to replay, or the
    /// replay reached it — so a copy this open's epoch flip opened as
    /// `joining` is `in_sync` (scale-audit L6): in the writer's memory and in
    /// `repl_copy`, where placement's `ack` promotion counts it. Only a
    /// flipped epoch's copies: a `joining` copy placement added is filled by
    /// its catch-up, and `replay_tail` writes a tail onto it without what came
    /// before. The replay moved only the copy's `_layout:cursor`; its
    /// `_repl:state` is where the claim read it, 0 on a new epoch, and the
    /// pump's pass over the queued commits moves it from there.
    async fn opened_copies_in_sync(&self, shard: i32) {
        if !self.flipped {
            return;
        }
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let Ok(copies) = self.cluster.copies(&set_id).await else {
            return;
        };
        for copy in copies {
            if copy.state == "joining" {
                self.writer.align_copy(&set_id, &copy.node_id, 0, 0).await;
            }
        }
    }

    /// The shards whose queue rebuild the open gave up on and whose back-off
    /// ended (scale-audit M10).
    async fn rebuild_due(&self) -> Vec<i32> {
        let now = Instant::now();
        self.rebuild_waiting
            .lock()
            .await
            .iter()
            .filter(|(_, (_, until, _))| *until <= now)
            .map(|(shard, _)| *shard)
            .collect()
    }

    /// One pump try at a shard whose queue the open could not rebuild
    /// (scale-audit M10): the same rebuild from the commit set, with one pass
    /// for the source. A shard whose apply lock is held now is left for the
    /// next tick; a try that fails again backs off, one that succeeds clears
    /// the wait.
    async fn rebuild_waiting_shard(&self, shard: i32) {
        let apply = self.shard_apply(shard);
        let Ok(_applying) = apply.try_lock() else {
            return;
        };
        let db = self.db.lock().await.clone();
        let set_id = shard_set_id(&db.db_id, db.epoch, shard);
        let rebuilt = async {
            let head = self.writer.head(&db.commit_set).await;
            let commit = store::load_set(self.cluster.pool(), &db.commit_set).await?;
            let mut source = self.commit_source(&commit, Duration::ZERO).await?;
            source.wait_through(&self.cluster, head).await?;
            self.rebuild_shard(shard, &source, head).await
        }
        .await;
        let mut waiting = self.rebuild_waiting.lock().await;
        match rebuilt {
            Ok(()) => {
                waiting.remove(&shard);
            }
            Err(err) => {
                eprintln!("surrealastic: queue rebuild {set_id}: {err:#}");
                let failures = waiting.get(&shard).map_or(0, |(n, _, _)| *n) + 1;
                waiting.insert(
                    shard,
                    (
                        failures,
                        Instant::now() + backoff_delay(REBUILD_BACKOFF, failures),
                        format!("{err:#}"),
                    ),
                );
            }
        }
    }
}

impl ShardFix for Inner {
    fn refill_copy<'a>(&'a self, set_id: &'a str, node: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move { self.refill_one(set_id, node).await.map(|_| ()) })
    }

    fn replay_after_cursor<'a>(&'a self, set_id: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move { self.replay_tail(set_id).await })
    }

    fn commit_floor<'a>(&'a self) -> BoxFut<'a, Option<i64>> {
        Box::pin(async move {
            let db = self.db.lock().await.clone();
            let cursors = self.cursors.lock().await;
            let mut floor: Option<i64> = None;
            for shard in 0..span(&db) {
                let cursor = *cursors.get(&shard)?;
                floor = Some(floor.map_or(cursor, |low| low.min(cursor)));
            }
            floor
        })
    }
}

/// Longest a write waits for a shard's apply lock before it queues its
/// commit for the pump. Normal contention clears in milliseconds; a refill
/// that has not marked the shard yet is the slow case.
const APPLY_WAIT: Duration = Duration::from_secs(1);

/// While alive, the shard is marked as being refilled.
struct RefillMark<'a> {
    inner: &'a Inner,
    shard: i32,
}

impl Drop for RefillMark<'_> {
    fn drop(&mut self) {
        let mut marks = self
            .inner
            .refilling
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(count) = marks.get_mut(&self.shard) {
            *count -= 1;
            if *count == 0 {
                marks.remove(&self.shard);
            }
        }
    }
}

/// What a refill writes into each copy it builds: the item table as of `L0`
/// (read page by page from `commit` while the copy is built, so it is never
/// held whole), and the commits after `L0` through `head`.
struct Fill {
    l0: i64,
    /// `L0`'s fence: the cursor the fill writes names `(l0, l0_fence)` (D5).
    l0_fence: i64,
    head: i64,
    /// The commit copy `L0`, the items, and the tail come from (H5).
    source: CommitSource,
    shard: i32,
    shard_count: i32,
    shard_count_next: Option<i32>,
    tail: Vec<TailCommit>,
}

/// A commit after `L0`, as a refill writes it: one shard body carrying its
/// items on the shard and the cursor.
struct TailCommit {
    lsn: i64,
    fence: i64,
    items: Vec<Item>,
}

impl Fill {
    /// The shard cursor once these bodies have landed.
    fn cursor(&self) -> i64 {
        self.head.max(self.l0)
    }

    /// The item with this key lands on the shard being filled.
    fn holds(&self, key: i64) -> anyhow::Result<bool> {
        Ok(shards_for(key, self.shard_count, self.shard_count_next)?.contains(&self.shard))
    }
}

/// One shard copy filled in its second database, not yet switched in.
struct BuiltCopy {
    node: String,
    /// The node's url, for the delayed removal of `current`.
    url: String,
    conn: Arc<crate::link::Conn>,
    /// The live database before the switch.
    current: String,
    built: String,
    /// This copy's rebuild lock, held until the switch is done.
    _build: crate::cluster::CopyBuild,
}

struct StoredItem {
    key: i64,
    item: String,
    tag: String,
    rids: Vec<String>,
    body: Body,
    /// The commit that last wrote the item: what a park records (M7).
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

fn group_items(
    items: Vec<Item>,
    count: i32,
    next: Option<i32>,
) -> anyhow::Result<BTreeMap<i32, Vec<Item>>> {
    let mut map: BTreeMap<i32, Vec<Item>> = BTreeMap::new();
    for item in items {
        let mut shards = shards_for(item.key, count, next)?;
        // Moved onto its last shard, copied onto any other: an item lands on
        // two only while a reshard is under way (scale-audit L12).
        let last = shards.pop();
        for shard in shards {
            note_item_copies(std::slice::from_ref(&item));
            map.entry(shard).or_default().push(item.clone());
        }
        if let Some(shard) = last {
            map.entry(shard).or_default().push(item);
        }
    }
    Ok(map)
}

fn push_manifest(mut body: Body, items: &[Item]) -> anyhow::Result<Body> {
    // The item body stays on the `_layout_item` upsert inside this same entry.
    // The queue row names the commit; a refill reads the body back from
    // `_repl_log` at this lsn (audit D7).
    let listed: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "key": item.key,
                "item": item.item,
                "tag": item.tag,
                "rids": item.rids,
                "delete": item.delete,
            })
        })
        .collect();
    let param = body.bind_value(Value::Array(listed));
    body.statement(&format!(
        "UPSERT type::thing('_layout_commit', $lsn) CONTENT {{ items: ${param}, fence: $fence }};"
    ))
}

/// Validate a single `Item.rids` entry: must be a valid record id (`Body`'s
/// parser) and must not name a table starting with `_` (review M4).
fn check_rid(rid: &str) -> anyhow::Result<()> {
    Body::new()
        .try_delete(rid)
        .with_context(|| format!("invalid rid {rid:?}"))?;
    if rid.starts_with('_') {
        anyhow::bail!("rid table must not start with `_`, got {rid:?}");
    }
    Ok(())
}

fn check_rids(rids: &[String]) -> anyhow::Result<()> {
    for rid in rids {
        check_rid(rid)?;
    }
    Ok(())
}

fn push_item(body: Body, item: &Item) -> anyhow::Result<Body> {
    check_rids(&item.rids)?;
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

/// Fraction of `REPL_ENTRY_BYTES` a single item may occupy.
pub const ITEM_BYTES_FRACTION: u32 = 4;

/// Maximum byte size of a single item for a given `REPL_ENTRY_BYTES` cap.
pub fn max_item_bytes(entry_bytes: u32) -> u32 {
    (entry_bytes / ITEM_BYTES_FRACTION).max(1)
}

/// One chunk when the job fits. Otherwise each piece stays within the entry limits.
/// An item whose body exceeds `max_item_bytes(max_bytes)` is rejected before any
/// lsn is issued (review H2). The items are moved into their chunks: nothing
/// of an item is copied here but the body its entry binds (scale-audit L12).
fn commit_chunks(
    commit_body: Body,
    items: Vec<Item>,
    max_docs: u32,
    max_bytes: u32,
) -> anyhow::Result<Vec<(Body, Vec<Item>)>> {
    let max_docs = max_docs.max(1);
    let max_bytes = max_bytes.max(1);
    let item_cap = max_item_bytes(max_bytes);
    let mut seen_keys: HashMap<i64, Option<&str>> = HashMap::with_capacity(items.len());
    for item in &items {
        check_rids(&item.rids)?;
        if item.delete {
            seen_keys.insert(item.key, None);
        } else {
            if let Some(Some(prev)) = seen_keys.get(&item.key) {
                if *prev != item.item {
                    anyhow::bail!("key collision");
                }
            }
            seen_keys.insert(item.key, Some(item.item.as_str()));
            let size = item.body.byte_len();
            if size > item_cap {
                anyhow::bail!(
                    "item too large: {size} bytes exceeds per-item cap of {item_cap} bytes"
                );
            }
        }
    }
    if (items.len() as u32) <= max_docs {
        let whole = finish_chunk(commit_body.clone(), &items)?;
        if whole.byte_len() <= max_bytes {
            return Ok(vec![(whole, items)]);
        }
    }
    let mut chunks = Vec::new();
    let mut prefix = commit_body.split_bytes(max_bytes);
    let mut carry = prefix.pop().unwrap_or_else(Body::new);
    for piece in prefix {
        chunks.push((push_manifest(piece, &[])?, Vec::new()));
    }
    const MANIFEST_OVERHEAD: u32 = 128;
    let mut carry_bytes = carry.byte_len();
    let mut batch: Vec<Item> = Vec::new();
    let mut batch_bytes = 0_u32;
    for item in items {
        let item_size = chunk_item_bytes(&item);
        let projected = carry_bytes
            .saturating_add(batch_bytes)
            .saturating_add(item_size)
            .saturating_add(MANIFEST_OVERHEAD);
        if !batch.is_empty() && (batch.len() as u32 >= max_docs || projected > max_bytes) {
            chunks.push((finish_chunk(std::mem::take(&mut carry), &batch)?, batch));
            carry_bytes = 0;
            batch = Vec::new();
            batch_bytes = 0;
        }
        let single_projected = carry_bytes
            .saturating_add(item_size)
            .saturating_add(MANIFEST_OVERHEAD);
        if batch.is_empty() && single_projected > max_bytes {
            if !carry.is_empty() {
                chunks.push((push_manifest(std::mem::take(&mut carry), &[])?, Vec::new()));
                carry_bytes = 0;
            }
            chunks.push((
                finish_chunk(Body::new(), std::slice::from_ref(&item))?,
                vec![item],
            ));
            continue;
        }
        batch.push(item);
        batch_bytes = batch_bytes.saturating_add(item_size);
    }
    if !batch.is_empty() || chunks.is_empty() {
        chunks.push((finish_chunk(carry, &batch)?, batch));
    } else if !carry.is_empty() {
        chunks.push((push_manifest(carry, &[])?, Vec::new()));
    }
    Ok(chunks)
}

/// Conservative byte size of one item in a commit chunk (`push_item` +
/// `push_manifest`), computed once per item so `commit_chunks` sizes chunks
/// incrementally instead of rebuilding the body per item (review H15).
/// The manifest does not carry the body (audit D7); `push_item` does, once.
fn chunk_item_bytes(item: &Item) -> u32 {
    let logged_len = item.body.logged_len() as usize;
    let rids_len: usize = item.rids.iter().map(|r| r.len() + 3).sum();
    let meta_len = item.item.len() + item.tag.len() + rids_len;
    let total = if item.delete {
        180 + meta_len
    } else {
        480 + meta_len + logged_len
    };
    total.min(u32::MAX as usize) as u32
}

fn finish_chunk(mut body: Body, items: &[Item]) -> anyhow::Result<Body> {
    for item in items {
        body = push_item(body, item)?;
    }
    push_manifest(body, items)
}

/// `_repl_log` rows of a range read, in lsn order, by reference: the row
/// array is sorted, never copied (scale-audit L12). A read that returned no
/// row is empty. A reply that is not rows (text that did not convert) is an
/// error: it is never read as an empty range (review H3).
pub(crate) fn log_rows_ref(value: &Value) -> anyhow::Result<Vec<&Value>> {
    let mut rows: Vec<&Value> = match value {
        Value::Array(rows) => rows.iter().collect(),
        Value::Object(_) => vec![value],
        Value::Null => Vec::new(),
        _ => anyhow::bail!("the log range did not return rows"),
    };
    rows.sort_by_key(|row| record_key(row.get("id")).unwrap_or(i64::MAX));
    Ok(rows)
}

/// The same rows, owned.
pub(crate) fn log_rows(value: &Value) -> anyhow::Result<Vec<Value>> {
    Ok(log_rows_ref(value)?.into_iter().cloned().collect())
}

/// The lsn and tag of each `_repl_log` row, in lsn order, from a read that
/// selected no body (`SELECT tag, <string> id AS id`). The tags a divergent
/// copy hands to `lost` never depend on a body parsing (review H3).
pub(crate) fn tags_from_log(value: &Value) -> anyhow::Result<Vec<(i64, String)>> {
    let mut tags = Vec::new();
    for row in log_rows_ref(value)? {
        if let Some(lsn) = record_key(row.get("id")) {
            let tag = row
                .get("tag")
                .and_then(|v| v.as_str())
                .unwrap_or("layout")
                .to_string();
            tags.push((lsn, tag));
        }
    }
    Ok(tags)
}

/// The entries of `_repl_log` rows, in lsn order, each carrying the fence of
/// the entry before it. A row whose body does not parse fails the read (see
/// `entry_from_log`).
pub(crate) fn entries_from_log(value: &Value, prev_fence: i64) -> anyhow::Result<Vec<Entry>> {
    let mut parsed = Vec::new();
    let mut fence_before = prev_fence;
    for row in log_rows_ref(value)? {
        if let Some(entry) = entry_from_log(row, fence_before)? {
            fence_before = entry.fence;
            parsed.push(entry);
        }
    }
    Ok(parsed)
}

/// The entry of one `_repl_log` row. `None` for a row without a record id.
/// A body that is not a logged body is an error naming the lsn: the row is
/// never replayed as an empty body (review H3). A refill checkpoint (`base`)
/// has no body to replay; only its lsn and fence are read.
pub(crate) fn entry_from_log(row: &Value, prev_fence: i64) -> anyhow::Result<Option<Entry>> {
    let Some(lsn) = record_key(row.get("id")) else {
        return Ok(None);
    };
    let tag = row
        .get("tag")
        .and_then(|v| v.as_str())
        .unwrap_or("layout")
        .to_string();
    let body = if tag == crate::writer::BASE_TAG {
        Body::new()
    } else {
        let body = Body::from_logged(row.get("body").unwrap_or(&Value::Null)).map_err(|err| {
            let err = anyhow::anyhow!("logged body at lsn {lsn} does not parse: {err}");
            eprintln!("surrealastic: {err}");
            err
        })?;
        if let Some(digest) = row
            .get("digest")
            .and_then(|v| v.as_str())
            .filter(|d| !d.is_empty())
        {
            if digest != body.digest() {
                anyhow::bail!("logged body digest mismatch at lsn {lsn}");
            }
        }
        if tag == "define" {
            crate::body::accept_define_sql(&body.sql())
                .with_context(|| format!("logged define body at lsn {lsn}"))?;
        }
        body
    };
    let at = match row.get("at") {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string().trim_matches('"').to_string(),
        None => String::new(),
    };
    Ok(Some(Entry {
        lsn,
        prev: lsn.saturating_sub(1),
        prev_fence,
        fence: json_i64(row, "fence").unwrap_or(0),
        tag,
        at,
        body,
    }))
}

/// The guard's first line. `replay_tail` writes the live database, so a writer
/// whose lease has moved must fail here instead of applying the body.
fn fenced_body(fence: i64, body: Body) -> anyhow::Result<Body> {
    Ok(Body::new()
        .statement(&format!(
            "LET $sf = (SELECT VALUE fence FROM ONLY _repl:state) ?? 0; IF $sf > {fence} {{ THROW \"fenced\" }};"
        ))?
        .append_body(body))
}

/// What a replayed body throws on a copy whose cursor already holds its commit.
const PAST_CURSOR: &str = "past-cursor";

/// A commit replayed onto a shard copy outside the log. The guard's fence
/// line first, then the copy's own cursor: a copy that already holds `commit`
/// (a refill landed after the replay chose its range, or a live apply got
/// there first) throws `past-cursor` and is left as it is, so a replay never
/// moves a copy's rows or cursor back.
fn replay_body(fence: i64, commit: i64, body: Body) -> anyhow::Result<Body> {
    fenced_body(
        fence,
        Body::new()
            .statement(&format!(
                "LET $replay_at = type::int((SELECT VALUE commit FROM _layout:cursor)[0] ?? 0); IF $replay_at >= {commit} {{ THROW \"{PAST_CURSOR}\" }};"
            ))?
            .append_body(body),
    )
}

/// One shard entry. Each item first removes the record ids its previous version
/// wrote on this shard and this version does not (`_layout_rids:{key}`), so a
/// doc that loses a row loses it here too. A delete removes both lists. The
/// lookup is by key on the shard's own data, so a replay gives the same rows.
fn shard_body(items: Vec<Item>, commit: i64, fence: i64, cursor: bool) -> anyhow::Result<Body> {
    let mut body = Body::new();
    for item in items {
        check_rids(&item.rids)?;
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
            body = body.append_body(item.body);
            body = body.statement(&format!(
                "UPSERT _layout_rids:{key} CONTENT {{ rids: ${rids} }}"
            ))?;
        }
    }
    if cursor {
        // `(commit, fence)`: a commit a later writer discards and reissues at
        // the same lsn is a different commit (review H5, D5).
        body = body.upsert(
            "_layout:cursor",
            json!({ "commit": commit, "fence": fence }),
        );
    }
    Ok(body)
}

/// One shard body written straight into the database a refill builds: no log
/// row and no fence check (`link::run_body`).
async fn run_filled(
    conn: &crate::link::Conn,
    namespace: &str,
    built: &str,
    items: &[Item],
    commit: i64,
    fence: i64,
    cursor: bool,
) -> anyhow::Result<()> {
    // The refill keeps `items` for the per-item retry a refusal runs, so
    // the body takes a copy of them here (scale-audit L12).
    note_item_copies(items);
    let body = shard_body(items.to_vec(), commit, fence, cursor)?;
    crate::link::run_body(conn, namespace, built, &body).await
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

/// A read is one `SELECT` that writes nothing (scale-audit M18). Called by
/// `Layout::read` and by the router before a statement is sent; the read-only
/// sign-in of the router's and the monitor's sockets is the line behind it.
pub(crate) fn accept_read(query: &str) -> anyhow::Result<()> {
    let sql = query.trim().trim_end_matches(';').trim();
    if sql.is_empty() || sql.contains(';') {
        anyhow::bail!("read is one select");
    }
    if let Some(word) = write_keyword(sql) {
        anyhow::bail!("read refuses {word}");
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

/// The write keywords a read refuses wherever they stand outside a string
/// literal: a `SELECT` can wrap a write in its `FROM` or `WHERE`, and `LET`
/// or `SLEEP` are not a read either. The first one found, upper-cased. A word
/// after `$` is a parameter's name.
const WRITE_KEYWORDS: [&str; 10] = [
    "UPDATE", "DELETE", "CREATE", "INSERT", "UPSERT", "RELATE", "DEFINE", "REMOVE", "LET", "SLEEP",
];

fn write_keyword(sql: &str) -> Option<&'static str> {
    let bytes = sql.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let b = bytes[at];
        if b == b'\'' || b == b'"' {
            at = literal_end(bytes, at);
        } else if b == b'`' {
            at = ident_end(bytes, at + 1, b'`');
        } else if let Some(rest) = sql.get(at..).filter(|rest| rest.starts_with('⟨')) {
            at = rest['⟨'.len_utf8()..]
                .find('⟩')
                .map_or(bytes.len(), |n| at + '⟨'.len_utf8() + n + '⟩'.len_utf8());
        } else if b.is_ascii_alphanumeric() || b == b'_' {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            let is_param = start > 0 && bytes[start - 1] == b'$';
            if !is_param {
                let word = sql[start..at].to_ascii_uppercase();
                if let Some(found) = WRITE_KEYWORDS.iter().find(|kw| **kw == word) {
                    return Some(found);
                }
            }
        } else {
            at += 1;
        }
    }
    None
}

/// The index just past the quoted identifier whose interior starts at `at`:
/// the closing delimiter ends it, and so does the end of the text.
fn ident_end(bytes: &[u8], at: usize, close: u8) -> usize {
    match bytes[at..].iter().position(|b| *b == close) {
        Some(n) => at + n + 1,
        None => bytes.len(),
    }
}

/// The index just past the string literal that starts at `at` (`'` or `"`):
/// a backslash escapes the next character, the quote ends the literal.
fn literal_end(bytes: &[u8], at: usize) -> usize {
    let quote = bytes[at];
    let mut i = at + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
        } else if bytes[i] == quote {
            return i + 1;
        } else {
            i += 1;
        }
    }
    bytes.len()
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
            tokio::time::timeout(PROBE_DIAL, cluster.maint_conn(&copy.node_id, &copy.url)).await
        else {
            continue;
        };
        match tokio::time::timeout(
            PROBE_DIAL,
            crate::link::raw(&conn, &set.namespace, &copy.database, &extra),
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

/// Queue, for the pump, every shard's commits after its cursor, and replay
/// them onto the copies that answer (review M3). Best effort: a shard whose
/// rebuild fails waits for the pump's retry with a back-off, and the open
/// goes on — a search copy that misses its bound does not take the writer
/// down. Only the claim before it may fail the open (scale-audit M10).
async fn rebuild_queue(inner: &Inner) {
    #[cfg(feature = "fault")]
    queue_rebuild_hold_point().await;
    let db = inner.db.lock().await.clone();
    let head = inner.writer.head(&db.commit_set).await;
    if head == 0 {
        // Nothing to replay: every shard is at the head, and a copy the epoch
        // flip opened as `joining` is `in_sync` from here (scale-audit L6).
        for shard in 0..span(&db) {
            inner.opened_copies_in_sync(shard).await;
        }
        return;
    }
    let source = async {
        let commit = store::load_set(inner.cluster.pool(), &db.commit_set).await?;
        let mut source = inner.commit_source(&commit, WAIT_THROUGH).await?;
        source.wait_through(&inner.cluster, head).await?;
        anyhow::Ok(source)
    }
    .await;
    let source = match source {
        Ok(source) => source,
        Err(err) => {
            eprintln!(
                "surrealastic: queue rebuild at open, {}: {err:#}",
                db.commit_set
            );
            let why = format!("{err:#}");
            let mut waiting = inner.rebuild_waiting.lock().await;
            for shard in 0..span(&db) {
                waiting
                    .entry(shard)
                    .or_insert((0, Instant::now(), why.clone()));
            }
            return;
        }
    };
    for shard in 0..span(&db) {
        let apply = inner.shard_apply(shard);
        let _applying = apply.lock().await;
        if let Err(err) = inner.rebuild_shard(shard, &source, head).await {
            let set_id = shard_set_id(&db.db_id, db.epoch, shard);
            eprintln!("surrealastic: queue rebuild at open, {set_id}: {err:#}");
            let why = format!("{err:#}");
            inner
                .rebuild_waiting
                .lock()
                .await
                .entry(shard)
                .or_insert((0, Instant::now(), why));
        }
    }
}

async fn refuse_filled(cluster: &Cluster, set_id: &str) -> anyhow::Result<()> {
    let set = store::load_set(cluster.pool(), set_id).await?;
    for copy in cluster.copies(set_id).await? {
        let conn = cluster.maint_conn(&copy.node_id, &copy.url).await?;
        let (applied, _) = crate::link::state_of(&conn, &set.namespace, &copy.database)
            .await
            .unwrap_or((0, 0));
        if applied > 0 {
            anyhow::bail!("refill refuses a database that still has rows");
        }
        let value = crate::link::query_json(
            &conn,
            &set.namespace,
            &copy.database,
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

/// `_layout_commit` from `from` through `to`, as `lsn -> (fence, items)`,
/// read from `source` only (review H5). The caller waited for the source to
/// hold `to`: an lsn with no row is an entry that is not a layout commit (a
/// `hole`, a definition), not a commit this copy has not applied yet. A row
/// written before fences were stored reads fence 0 (unknown).
async fn read_commits(
    cluster: &Cluster,
    source: &CommitSource,
    from: i64,
    to: i64,
) -> anyhow::Result<BTreeMap<i64, (i64, Vec<Item>)>> {
    let mut out = BTreeMap::new();
    if from > to {
        return Ok(out);
    }
    let batch = i64::from(cluster.config().catchup_batch.max(1));
    let conn = cluster.maint_conn(&source.node, &source.url).await?;
    // A key range per slice: the commit lsn is the record id, so this is a
    // range read in lsn order, never a table scan.
    let mut next = from;
    while next <= to {
        let end = next.saturating_add(batch - 1).min(to);
        let sql =
            format!("SELECT items, fence, <string> id AS id FROM _layout_commit:{next}..={end};");
        let value =
            crate::link::query_logged(&conn, &source.namespace, &source.database, &sql).await?;
        let rows = match value {
            Value::Array(rows) => rows,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        let mut page = Vec::new();
        let mut needs_log = false;
        for row in rows {
            if let Some(lsn) = record_key(row.get("id")) {
                let fence = json_i64(&row, "fence").unwrap_or(0);
                let items = items_from(row.get("items"))
                    .with_context(|| format!("_layout_commit:{lsn} does not parse"))?;
                let omitted = omitted_body_keys(row.get("items"));
                if !omitted.is_empty() {
                    needs_log = true;
                }
                page.push((lsn, fence, items, omitted));
            }
        }
        let logged = if needs_log {
            log_entries(&conn, source, next, end).await?
        } else {
            BTreeMap::new()
        };
        for (lsn, fence, mut items, omitted) in page {
            if !omitted.is_empty() {
                let entry = logged
                    .get(&lsn)
                    .with_context(|| format!("_repl_log:{lsn} has no body for the commit queue"))?;
                let bodies = item_bodies_from_entry(entry)?;
                for item in &mut items {
                    if !omitted.contains(&item.key) {
                        continue;
                    }
                    item.body = bodies.get(&item.key).cloned().with_context(|| {
                        format!("_repl_log:{lsn} has no body for item {}", item.key)
                    })?;
                }
            }
            out.insert(lsn, (fence, items));
        }
        if end == i64::MAX {
            break;
        }
        next = end + 1;
    }
    Ok(out)
}

/// The one commit-set copy a refill, a queue rebuild, or a replay reads
/// (review H5): `in_sync`, not being caught up, and at the writer's head.
/// `L0`, `_layout_item`, and the `_layout_commit` tail all come from it, so a
/// refill never mixes copies, and never reads a tip the writer did not ack.
struct CommitSource {
    node: String,
    url: String,
    namespace: String,
    database: String,
    /// Its `(applied_lsn, applied_fence)` when last read: `L0` and its fence.
    applied: i64,
    fence: i64,
}

impl CommitSource {
    /// Wait until the source holds `through` (a refill's tail reads it from
    /// this copy alone). It is at the head the writer had when it was chosen;
    /// a later head is one more ack away.
    async fn wait_through(&mut self, cluster: &Cluster, through: i64) -> anyhow::Result<()> {
        let deadline = std::time::Instant::now() + WAIT_THROUGH;
        while self.applied < through {
            let conn = cluster.maint_conn(&self.node, &self.url).await?;
            let (applied, fence) =
                crate::link::state_of(&conn, &self.namespace, &self.database).await?;
            self.applied = applied;
            self.fence = fence;
            if applied >= through {
                break;
            }
            if std::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "commit copy {} is at {applied}, not at {through}",
                    self.node
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    /// The fence the commit set holds for `lsn`: its `_layout_commit` row, or
    /// its log row. `None` when neither is left (trimmed), so not comparable.
    async fn fence_of(&self, cluster: &Cluster, lsn: i64) -> Option<i64> {
        for sql in [
            format!("SELECT VALUE fence FROM _layout_commit:{lsn};"),
            format!("SELECT VALUE fence FROM _repl_log:{lsn};"),
        ] {
            let value = cluster
                .maint_json(&self.node, &self.url, &self.namespace, &self.database, &sql)
                .await
                .ok()?;
            if let Some(fence) = log_id(&value).filter(|fence| *fence > 0) {
                return Some(fence);
            }
        }
        None
    }
}

/// Test hook (fault builds): the nodes whose commit-set copy `commit_source`
/// skips until released, so no in-sync copy answers — a copy whose socket
/// gate stays busy past its 400 ms bound (scale-audit M10). Process-wide: the
/// hook is read before the layout's `Inner` exists, and the live suites open
/// one layout at a time.
#[cfg(feature = "fault")]
static HELD_SOURCES: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Test hook: `commit_source` passes that skipped a held copy.
#[cfg(feature = "fault")]
static SOURCE_HOLDS: AtomicU64 = AtomicU64::new(0);

/// `true` while `node`'s commit-set copy is held; counts the pass.
#[cfg(feature = "fault")]
fn source_held(node: &str) -> bool {
    let held = HELD_SOURCES
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .contains(node);
    if held {
        SOURCE_HOLDS.fetch_add(1, Ordering::Relaxed);
    }
    held
}

#[cfg(feature = "fault")]
impl Layout {
    /// Test hook: `commit_source` finds no answering copy on `node` until
    /// `hold_commit_source(node, false)`.
    pub fn hold_commit_source(node: &str, hold: bool) {
        let mut held = HELD_SOURCES.lock().unwrap_or_else(|err| err.into_inner());
        if hold {
            held.insert(node.to_string());
        } else {
            held.remove(node);
        }
    }

    /// Test hook: how many `commit_source` passes skipped a held copy so far.
    pub fn commit_source_holds() -> u64 {
        SOURCE_HOLDS.load(Ordering::Relaxed)
    }

    /// Test hook: the open's queue rebuild stops before it touches a shard,
    /// until `hold_queue_rebuild(false)`; `queue_rebuild_waiting` says so.
    /// Process-wide, as `hold_commit_source`: the hook is read before the
    /// layout is returned, and the live suites open one layout at a time.
    pub fn hold_queue_rebuild(hold: bool) {
        QUEUE_REBUILD_HELD.store(hold, Ordering::Relaxed);
    }

    /// Test hook: the open's queue rebuild is waiting on `hold_queue_rebuild`.
    pub fn queue_rebuild_waiting() -> bool {
        QUEUE_REBUILD_WAITING.load(Ordering::Relaxed)
    }
}

/// Test hooks (fault builds) of `hold_queue_rebuild`: whether the open's queue
/// rebuild is held, and whether it is waiting.
#[cfg(feature = "fault")]
static QUEUE_REBUILD_HELD: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "fault")]
static QUEUE_REBUILD_WAITING: AtomicBool = AtomicBool::new(false);

/// Where `rebuild_queue` waits while it is held, raising `queue_rebuild_waiting`.
#[cfg(feature = "fault")]
async fn queue_rebuild_hold_point() {
    while QUEUE_REBUILD_HELD.load(Ordering::Relaxed) {
        QUEUE_REBUILD_WAITING.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    QUEUE_REBUILD_WAITING.store(false, Ordering::Relaxed);
}

/// The items of one `_layout_commit` row. An entry that is not an item is an
/// error naming its key: it is never dropped, and a document never goes
/// missing from a shard without the read failing (review H3).
fn items_from(value: Option<&Value>) -> anyhow::Result<Vec<Item>> {
    let Some(Value::Array(rows)) = value else {
        anyhow::bail!("logged items are not a list");
    };
    rows.iter()
        .enumerate()
        .map(|(at, row)| {
            let item = row.get("key").map(|k| k.to_string()).unwrap_or_default();
            let name = if item.is_empty() {
                format!("entry {at}")
            } else {
                format!("item {item}")
            };
            item_from(row).with_context(|| format!("logged {name} does not parse"))
        })
        .collect()
}

/// Keys whose queue element has no `body`. A refill fills those from
/// `_repl_log` at the commit lsn (audit D7). A delete has no shard body.
/// A row that still stores `body` (a writer from before D7) is not listed.
fn omitted_body_keys(value: Option<&Value>) -> Vec<i64> {
    let Some(Value::Array(rows)) = value else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| match row.get("body") {
            None | Some(Value::Null) => true,
            Some(_) => false,
        })
        .filter(|row| !row.get("delete").and_then(|v| v.as_bool()).unwrap_or(false))
        .filter_map(|row| json_i64(row, "key"))
        .collect()
}

/// `_repl_log` bodies for `from..=to`, one range read. A body that does not
/// parse fails the read, naming the lsn (review H3).
async fn log_entries(
    conn: &crate::link::Conn,
    source: &CommitSource,
    from: i64,
    to: i64,
) -> anyhow::Result<BTreeMap<i64, Body>> {
    let sql =
        format!("SELECT body, digest, tag, fence, <string> id AS id FROM _repl_log:{from}..={to};");
    let value = crate::link::query_logged(conn, &source.namespace, &source.database, &sql).await?;
    let mut out = BTreeMap::new();
    for row in log_rows_ref(&value)? {
        if let Some(entry) = entry_from_log(row, 0)? {
            out.insert(entry.lsn, entry.body);
        }
    }
    Ok(out)
}

/// Item bodies bound by this commit entry's `_layout_item` upserts. The
/// queue row no longer stores them (audit D7).
fn item_bodies_from_entry(entry: &Body) -> anyhow::Result<HashMap<i64, Body>> {
    let mut found = HashMap::new();
    for statement in entry.statements() {
        let Some(key) = layout_item_upsert_key(statement) else {
            continue;
        };
        let Some(name) = body_param_name(statement) else {
            continue;
        };
        let value = entry.params().get(name).with_context(|| {
            format!("logged body of item {key} is missing from the commit entry")
        })?;
        let body = Body::from_logged(value)
            .with_context(|| format!("logged body of item {key} does not parse"))?;
        crate::body::reject_reserved_tables(&body.sql())
            .with_context(|| format!("logged body of item {key}"))?;
        found.insert(key, body);
    }
    Ok(found)
}

fn layout_item_upsert_key(statement: &str) -> Option<i64> {
    let marker = "UPSERT _layout_item:";
    let start = statement.find(marker)? + marker.len();
    let rest = &statement[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    rest[..end].parse().ok()
}

fn body_param_name(statement: &str) -> Option<&str> {
    let marker = "body: $";
    let start = statement.find(marker)? + marker.len();
    let rest = &statement[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some(&rest[..end])
    }
}

fn item_from(row: &Value) -> anyhow::Result<Item> {
    let key = json_i64(row, "key").context("key")?;
    let body = match row.get("body") {
        None | Some(Value::Null) => Body::new(),
        Some(value) => {
            let body = Body::from_logged(value)
                .with_context(|| format!("logged body of item {key} does not parse"))?;
            crate::body::reject_reserved_tables(&body.sql())
                .with_context(|| format!("logged body of item {key}"))?;
            body
        }
    };
    let rids: Vec<String> = row
        .get("rids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    check_rids(&rids).with_context(|| format!("logged rids of item {key}"))?;
    Ok(Item {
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
        delete: row.get("delete").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

/// `_layout_item` of a commit set, one key page (`REPL_CATCHUP_BATCH` ids) at
/// a time, from an in-sync copy, read in two phases: the ids of the page,
/// then the bodies of the keys the caller keeps among them, by key. A refill
/// writes each page before it reads the next, so the item table is never held
/// whole (review L5), and one shard's refill does not read the other shards'
/// bodies (review L14).
struct ItemPages {
    conn: Arc<crate::link::Conn>,
    namespace: String,
    database: String,
    batch: u32,
    /// The key the next page starts at. `None` before the first page.
    from: Option<i64>,
    done: bool,
    /// Test hook: the rows each read returned a body for.
    #[cfg(feature = "fault")]
    cluster: Cluster,
}

impl ItemPages {
    async fn open(cluster: &Cluster, source: &CommitSource) -> anyhow::Result<Self> {
        let conn = cluster.maint_conn(&source.node, &source.url).await?;
        Ok(Self {
            conn,
            namespace: source.namespace.clone(),
            database: source.database.clone(),
            batch: cluster.config().catchup_batch.max(1),
            from: None,
            done: false,
            #[cfg(feature = "fault")]
            cluster: cluster.clone(),
        })
    }

    /// The next page, `None` after the last one: the keys of `batch` rows,
    /// ids only. Pages by key: each page starts after the last key read, so a
    /// row is read once even while commits are being written. The id is the key.
    async fn next(&mut self) -> anyhow::Result<Option<Vec<i64>>> {
        if self.done {
            return Ok(None);
        }
        let range = match self.from {
            None => "_layout_item:..".to_string(),
            Some(key) => format!("_layout_item:{key}.."),
        };
        let batch = self.batch;
        let sql = format!("SELECT <string> id AS id FROM {range} LIMIT {batch};");
        let value =
            crate::link::query_logged(&self.conn, &self.namespace, &self.database, &sql).await?;
        let rows = match value {
            Value::Array(rows) => rows,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        if rows.is_empty() {
            self.done = true;
            return Ok(None);
        }
        let count = rows.len();
        let mut page = Vec::with_capacity(rows.len());
        for row in rows {
            page.push(
                json_i64(&row, "key")
                    .or_else(|| record_key(row.get("id")))
                    .context("item key")?,
            );
        }
        if (count as u32) < batch {
            self.done = true;
        }
        // Ids are integers: the next page starts at the key after the last one.
        match page.last().copied().context("item page")?.checked_add(1) {
            Some(next) => self.from = Some(next),
            None => self.done = true,
        }
        Ok(Some(page))
    }

    /// The rows of `keys` with their bodies, read by key. A key deleted since
    /// its page was read has no row here and is not returned.
    async fn bodies(&self, keys: &[i64]) -> anyhow::Result<Vec<StoredItem>> {
        let targets = keys
            .iter()
            .map(|key| format!("_layout_item:{key}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql =
            format!("SELECT item, tag, rids, body, commit, <string> id AS id FROM {targets};");
        let value =
            crate::link::query_logged(&self.conn, &self.namespace, &self.database, &sql).await?;
        let rows = match value {
            Value::Array(rows) => rows,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        let mut page = Vec::with_capacity(rows.len());
        for row in rows {
            let key = json_i64(&row, "key")
                .or_else(|| record_key(row.get("id")))
                .context("item key")?;
            // A body that does not parse stops the refill here, naming the
            // row: the shard is not rebuilt without the document (review H3).
            let body = Body::from_logged(row.get("body").unwrap_or(&Value::Null))
                .with_context(|| format!("logged body of _layout_item:{key} does not parse"))?;
            #[cfg(feature = "fault")]
            self.cluster.note_refill_body(key);
            crate::body::reject_reserved_tables(&body.sql())
                .with_context(|| format!("logged body of _layout_item:{key}"))?;
            let rids: Vec<String> = row
                .get("rids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            check_rids(&rids).with_context(|| format!("logged rids of _layout_item:{key}"))?;
            page.push(StoredItem {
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
        Ok(page)
    }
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

pub(crate) fn json_i64(value: &Value, field: &str) -> Option<i64> {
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
    let conn = cluster.maint_conn(node_id, url).await?;
    crate::link::exec(
        &conn,
        &format!(
            "USE NS {}; REMOVE DATABASE IF EXISTS {};",
            crate::guard::quote_ident(namespace)?,
            crate::guard::quote_ident(database)?
        ),
    )
    .await?;
    Ok(())
}

/// Databases a rebuild made for `node`'s copy of the set stored under
/// `set_database`: `{set}__{node}` and `{set}__{node}__f{fence}[b]`. The set's
/// own name is not listed.
pub async fn built_databases(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    set_database: &str,
) -> anyhow::Result<Vec<String>> {
    let conn = cluster.maint_conn(node_id, url).await?;
    let mut names: Vec<String> = crate::writer::namespace_databases(&conn, namespace, set_database)
        .await?
        .into_iter()
        .filter(|name| {
            name != set_database
                && crate::writer::built_fence(set_database, node_id, name).is_some()
        })
        .collect();
    names.sort();
    Ok(names)
}

/// Whether the current epoch's shards hold history: `Some(true)` when a copy
/// that answers has a cursor or a position above 0, `Some(false)` when copies
/// answer and none has, `None` when no copy answers.
async fn shard_history(cluster: &Cluster, row: &LayoutRow) -> Option<bool> {
    let mut answered = false;
    for shard in 0..span(row) {
        let set_id = shard_set_id(&row.db_id, row.epoch, shard);
        let Ok(set) = store::load_set(cluster.pool(), &set_id).await else {
            continue;
        };
        let Ok(copies) = cluster.copies(&set_id).await else {
            continue;
        };
        for copy in copies {
            let Ok(value) = cluster
                .maint_json(
                    &copy.node_id,
                    &copy.url,
                    &set.namespace,
                    &copy.database,
                    "SELECT commit FROM _layout:cursor;",
                )
                .await
            else {
                continue;
            };
            answered = true;
            if json_i64(&value, "commit").unwrap_or(0) > 0 {
                return Some(true);
            }
            if let Ok(state) = cluster
                .maint_json(
                    &copy.node_id,
                    &copy.url,
                    &set.namespace,
                    &copy.database,
                    "SELECT applied_lsn FROM _repl:state;",
                )
                .await
            {
                if json_i64(&state, "applied_lsn").unwrap_or(0) > 0 {
                    return Some(true);
                }
            }
        }
    }
    answered.then_some(false)
}

/// `{database}__e{epoch}`, replacing an earlier `__e{n}` suffix.
fn epoch_database(database: &str, epoch: i32) -> String {
    let base = match database.rsplit_once("__e") {
        Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => database,
    };
    format!("{base}__e{epoch}")
}

/// Move the layout to the next epoch (review H7). Each shard set of the new
/// epoch has the same nodes, pool, namespace, copies, and ack as the one it
/// replaces, and a database of its own. Its copies open `joining`: the queue
/// rebuild makes them `in_sync` once the shard is at the head, so no read
/// goes to a database that is still empty (scale-audit L6). The sets are
/// written first and the epoch last, so a crash in between leaves the layout
/// on the old epoch and the next open moves it again. Readers follow
/// `layout_db.epoch`.
async fn flip_epoch(cluster: &Cluster, row: &LayoutRow) -> anyhow::Result<LayoutRow> {
    let next = row.epoch + 1;
    for shard in 0..span(row) {
        let old = shard_set_id(&row.db_id, row.epoch, shard);
        let set = store::load_set(cluster.pool(), &old).await?;
        let copies = cluster.copies(&old).await?;
        let set_id = shard_set_id(&row.db_id, next, shard);
        cluster
            .upsert_set(&store::SetRow {
                set_id: set_id.clone(),
                database: epoch_database(&set.database, next),
                ..set
            })
            .await?;
        for copy in copies {
            cluster
                .upsert_copy(&set_id, &copy.node_id, "joining")
                .await?;
        }
    }
    if !store::set_layout_epoch(cluster.pool(), &row.db_id, row.epoch, next).await? {
        anyhow::bail!("{}: the epoch moved during the flip", row.db_id);
    }
    eprintln!(
        "surrealastic: {}: commit set restarted; shards move to epoch {next}",
        row.db_id
    );
    Ok(LayoutRow {
        epoch: next,
        ..row.clone()
    })
}

/// Remove the shard sets of epochs before `row.epoch`: every database each
/// copy holds for the set, then its rows. Best effort.
async fn drop_old_epochs(cluster: &Cluster, row: &LayoutRow) {
    let Ok(ids) = store::layout_sets(cluster.pool(), &row.db_id).await else {
        return;
    };
    for set_id in ids {
        let Some((db_id, epoch, _)) = shard_set_parts(&set_id) else {
            continue;
        };
        if db_id != row.db_id || epoch >= row.epoch {
            continue;
        }
        let Ok(set) = store::load_set(cluster.pool(), &set_id).await else {
            continue;
        };
        let Ok(copies) = cluster.copies(&set_id).await else {
            continue;
        };
        for copy in copies {
            let Ok(Ok(conn)) =
                tokio::time::timeout(PROBE_DIAL, cluster.maint_conn(&copy.node_id, &copy.url))
                    .await
            else {
                continue;
            };
            let mut names =
                crate::writer::namespace_databases(&conn, &set.namespace, &copy.database)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|name| {
                        crate::writer::built_fence(&set.database, &copy.node_id, name).is_some()
                    })
                    .collect::<Vec<_>>();
            if !names.contains(&copy.database) {
                names.push(copy.database.clone());
            }
            let mut removed = true;
            for name in names {
                if crate::writer::drop_database(&conn, &set.namespace, &name)
                    .await
                    .is_err()
                {
                    removed = false;
                }
            }
            if removed {
                let _ = store::drop_copy_row(cluster.pool(), &set_id, &copy.node_id).await;
            }
        }
    }
}

/// Follow the cluster's node snapshots: one `LISTEN repl_map` and one
/// `repl_node` read per change for the whole process, not per layout
/// (monitor review M2). The snapshot is also reloaded every
/// `REPL_MAP_RELOAD_MS`, in case a notice is missed.
async fn watch_nodes(inner: Arc<Inner>, stop: Arc<AtomicBool>) {
    let mut snaps = inner.cluster.node_snapshots();
    while !stop.load(Ordering::Relaxed) && !inner.writer.is_stopped() {
        let snap = snaps.borrow_and_update().clone();
        if !snap.rows.is_empty() {
            inner
                .apply_nodes(&snap.rows, snap.at, snap.map_changed)
                .await;
        }
        if snaps.changed().await.is_err() {
            break;
        }
    }
}

/// TCP connect and the health read. A claim bounds each state read to this/// TCP connect and the health read. A claim bounds each state read to this
/// so a cached socket cannot hold the lease (recover-5 M3).
pub(crate) const PROBE_DIAL: Duration = Duration::from_millis(400);

pub(crate) async fn node_ready(url: &str, tls_ca: &str) -> bool {
    let url = url.to_string();
    let tls_ca = tls_ca.to_string();
    tokio::task::spawn_blocking(move || probe(&url, &tls_ca))
        .await
        .unwrap_or(false)
}

fn probe(url: &str, tls_ca: &str) -> bool {
    let (secure, rest) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("wss://"))
    {
        (true, rest)
    } else if let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("ws://"))
    {
        (false, rest)
    } else if url.contains("://") {
        return false;
    } else {
        (false, url)
    };
    let authority = rest.trim_end_matches('/');
    let Some((host, port_str)) = authority.rsplit_once(':') else {
        return false;
    };
    let Ok(port) = port_str.parse::<u16>() else {
        return false;
    };
    let host_clean = host.trim_matches(['[', ']']);
    let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&(host_clean, port)) else {
        return false;
    };
    let started = std::time::Instant::now();
    let mut stream = None;
    for addr in addrs {
        let Some(remaining) = PROBE_DIAL.checked_sub(started.elapsed()) else {
            return false;
        };
        if let Ok(s) = TcpStream::connect_timeout(&addr, remaining) {
            stream = Some(s);
            break;
        }
    }
    let Some(mut stream) = stream else {
        return false;
    };
    let Some(remaining) = PROBE_DIAL.checked_sub(started.elapsed()) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(remaining));
    let _ = stream.set_write_timeout(Some(remaining));
    if secure {
        let Ok(tls) = crate::link::tls_config(tls_ca) else {
            return false;
        };
        let Ok(name) = rustls::pki_types::ServerName::try_from(host_clean.to_string()) else {
            return false;
        };
        let Ok(conn) = rustls::ClientConnection::new(Arc::new(tls), name) else {
            return false;
        };
        let mut tls_stream = rustls::StreamOwned::new(conn, stream);
        probe_http(&mut tls_stream, authority)
    } else {
        probe_http(&mut stream, authority)
    }
}

fn probe_http(stream: &mut (impl Read + Write), authority: &str) -> bool {
    let request = format!("GET /health HTTP/1.0\r\nHost: {authority}\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut buf = [0_u8; 16];
    matches!(stream.read(&mut buf), Ok(n) if n > 0 && buf[..n].starts_with(b"HTTP"))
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

    /// scale-audit M18: a read is one `SELECT` that writes nothing, wherever
    /// the write keyword stands, and the refusal names it. A keyword inside a
    /// string literal, or after `$`, is text.
    #[test]
    fn a_read_refuses_a_write_anywhere() {
        for (sql, word) in [
            ("UPDATE row SET n = 1", "UPDATE"),
            ("update row set n = 1", "UPDATE"),
            (
                "SELECT * FROM (UPDATE row SET n = 1 RETURN AFTER)",
                "UPDATE",
            ),
            ("SELECT * FROM row WHERE n IN (DELETE row)", "DELETE"),
            ("SELECT VALUE n FROM (CREATE row:2 SET n = 2)", "CREATE"),
            ("SELECT * FROM (INSERT INTO row { id: 3, n: 3 })", "INSERT"),
            ("SELECT * FROM (UPSERT row:4 SET n = 4)", "UPSERT"),
            ("SELECT * FROM (RELATE row:1->rel->row:2)", "RELATE"),
            ("SELECT * FROM (DEFINE TABLE x SCHEMALESS)", "DEFINE"),
            ("SELECT * FROM (REMOVE TABLE row)", "REMOVE"),
            ("SELECT * FROM (LET $x = 1)", "LET"),
            ("SELECT * FROM (SLEEP 1s)", "SLEEP"),
            ("SELECT SLEEP FROM row", "SLEEP"),
            ("SELECT time::sleep(1s) FROM row", "SLEEP"),
            (
                "SELECT * FROM row WHERE note = 'a' + update + 'b'",
                "UPDATE",
            ),
            ("SELECT * FROM ⟨it's⟩, (UPDATE row SET n = 1)", "UPDATE"),
            ("SELECT * FROM `it's`, (DELETE row)", "DELETE"),
        ] {
            let err = accept_read(sql).expect_err(sql);
            assert_eq!(err.to_string(), format!("read refuses {word}"), "{sql}");
        }
        for sql in [
            "SELECT * FROM row",
            "SELECT text FROM heading WHERE text @1@ 'update delete create' ORDER BY score DESC LIMIT 5",
            "SELECT key, norm FROM mention WHERE norm = 'create' LIMIT 20",
            "SELECT * FROM heading:['update', 'h1']",
            "SELECT type::string(id) AS rid, updated_at, created_by FROM page",
            "SELECT * FROM row WHERE note = \"an 'update' inside\"",
            "SELECT * FROM row WHERE note = 'it\\'s created'",
            "SELECT * FROM row WHERE note = 'it \\\\ update'",
            "SELECT $update AS p",
            "SELECT d'2026-01-01T00:00:00Z' AS at FROM row",
            "SELECT * FROM ⟨créated⟩ WHERE é = 1",
        ] {
            accept_read(sql).unwrap_or_else(|err| panic!("{sql}: {err}"));
        }
    }

    #[tokio::test]
    async fn node_ready_accepts_hostnames_ws_and_tls() {
        use std::io::{BufReader, Read, Write};
        use std::net::TcpListener;
        use std::process::Command;
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind health listener");
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0_u8; 256];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.flush();
            }
        });

        assert!(
            super::node_ready(&format!("127.0.0.1:{port}"), "").await,
            "bare IP:port should be ready"
        );
        assert!(
            super::node_ready(&format!("localhost:{port}"), "").await,
            "localhost:{port} should be ready"
        );
        assert!(
            super::node_ready(&format!("http://localhost:{port}"), "").await,
            "http://localhost:{port} should be ready"
        );
        assert!(
            super::node_ready(&format!("ws://127.0.0.1:{port}"), "").await,
            "ws://127.0.0.1:{port} should be ready"
        );
        let _ = server.join();

        // TLS (`wss://` and `https://`) behind the same self-signed CA shape used by `live::tls`.
        let dir =
            std::env::temp_dir().join(format!("surrealastic-probe-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        let made = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
                "-days",
                "1",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1,DNS:localhost",
                "-addext",
                "basicConstraints=CA:FALSE",
                "-addext",
                "keyUsage=digitalSignature,keyEncipherment",
                "-addext",
                "extendedKeyUsage=serverAuth",
            ])
            .output()
            .expect("openssl");
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let cert_pem = std::fs::read(&cert_path).unwrap();
        let key_pem = std::fs::read(&key_path).unwrap();
        let certs: Vec<_> = rustls_pemfile::certs(&mut BufReader::new(cert_pem.as_slice()))
            .collect::<Result<_, _>>()
            .unwrap();
        let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem.as_slice()))
            .unwrap()
            .expect("private key");
        let provider = rustls::crypto::ring::default_provider();
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.into())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .unwrap(),
        );
        let tls_listener = TcpListener::bind("127.0.0.1:0").expect("bind tls listener");
        let tls_port = tls_listener.local_addr().unwrap().port();
        let tls_server = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((tcp, _)) = tls_listener.accept() else {
                    break;
                };
                let conn = rustls::ServerConnection::new(Arc::clone(&server_cfg)).unwrap();
                let mut stream = rustls::StreamOwned::new(conn, tcp);
                let mut buf = [0_u8; 256];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.flush();
            }
        });
        let ca = cert_path.to_str().unwrap();
        assert!(
            super::node_ready(&format!("wss://127.0.0.1:{tls_port}"), ca).await,
            "wss://127.0.0.1:{tls_port} should be ready"
        );
        assert!(
            super::node_ready(&format!("wss://localhost:{tls_port}"), ca).await,
            "wss://localhost:{tls_port} should be ready"
        );
        let _ = tls_server.join();
        let _ = std::fs::remove_dir_all(&dir);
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

    /// scale-audit M7 (D6): a first park costs the pump nothing beyond its
    /// tick; each park in a row doubles the wait, up to ten seconds.
    #[test]
    fn a_park_backs_the_pump_off_only_when_it_repeats() {
        use std::time::Duration;
        assert_eq!(super::park_backoff(1), super::PUMP_TICK);
        assert_eq!(super::park_backoff(2), Duration::from_millis(400));
        assert_eq!(super::park_backoff(6), Duration::from_millis(6400));
        assert_eq!(super::park_backoff(7), super::PARK_BACKOFF_MAX);
        assert_eq!(super::park_backoff(1000), super::PARK_BACKOFF_MAX);
    }

    #[test]
    fn a_small_commit_stays_one_entry() {
        let item = sample_item(1);
        let chunks =
            super::commit_chunks(super::Body::new(), vec![item], 256, 4 * 1024 * 1024).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].1.len(), 1);
    }

    #[test]
    fn a_large_commit_splits_on_the_doc_cap() {
        let items: Vec<_> = (0..300).map(sample_item).collect();
        let chunks = super::commit_chunks(super::Body::new(), items, 256, u32::MAX).unwrap();
        assert_eq!(chunks.len(), 2, "{}", chunks.len());
        assert_eq!(chunks[0].1.len(), 256);
        assert_eq!(chunks[1].1.len(), 44);
        for (body, packed) in &chunks {
            assert!(body.byte_len() > 0);
            assert!(packed.len() <= 256);
        }
    }

    #[test]
    fn one_oversized_item_is_rejected() {
        let item = sample_item(7);
        let err = super::commit_chunks(super::Body::new(), vec![item], 256, 40)
            .expect_err("item over the per-item cap must be rejected");
        assert!(
            err.to_string().contains("item too large"),
            "expected 'item too large', got: {err:#}"
        );
    }

    /// review H8 / D3: a key collision within a multi-item job is rejected
    /// before chunk 1 is issued.
    #[test]
    fn commit_chunks_rejects_within_job_key_collision() {
        let first = sample_item(7);
        let mut second = sample_item(7);
        second.item = "other".into();
        let err = super::commit_chunks(super::Body::new(), vec![first, second], 1, 4 * 1024 * 1024)
            .expect_err("within-job key collision must be rejected before chunk 1");
        assert!(
            err.to_string().contains("key collision"),
            "expected 'key collision', got: {err:#}"
        );
    }

    /// review H15: commit_chunks must scale linearly, not quadratically, on
    /// 4,000 Venus-shaped (~1.5 KB) items.
    #[test]
    fn commit_chunks_is_linear_on_4000_venus_shaped_items() {
        let max_bytes = 4 * 1024 * 1024_u32;
        let payload = "x".repeat(300);
        let make_items = |count: i64| -> Vec<super::Item> {
            (0..count)
                .map(|n| {
                    let mut body = super::Body::new().upsert(
                        &format!("page:doc{n}"),
                        serde_json::json!({"id": n, "title": format!("Document {n}"), "summary": payload}),
                    );
                    let mut rids = vec![format!("page:doc{n}")];
                    for b in 0..3 {
                        let rid = format!("block:['doc{n}', 'b{b}']");
                        body = body.upsert(
                            &rid,
                            serde_json::json!({"doc": n, "idx": b, "text": payload}),
                        );
                        rids.push(rid);
                    }
                    super::Item {
                        key: n,
                        item: format!("doc:{n}"),
                        tag: "project".into(),
                        rids,
                        body,
                        delete: false,
                    }
                })
                .collect()
        };

        let items_2000 = make_items(2000);
        let t0 = std::time::Instant::now();
        let chunks_2000 =
            super::commit_chunks(super::Body::new(), items_2000, 256, max_bytes).unwrap();
        let t_2000 = t0.elapsed();
        assert!(!chunks_2000.is_empty());

        let items_4000 = make_items(4000);
        let t1 = std::time::Instant::now();
        let chunks_4000 =
            super::commit_chunks(super::Body::new(), items_4000, 256, max_bytes).unwrap();
        let t_4000 = t1.elapsed();

        let total_items: usize = chunks_4000.iter().map(|(_, items)| items.len()).sum();
        assert_eq!(total_items, 4000);
        for (body, packed) in &chunks_4000 {
            assert!(
                body.byte_len() <= max_bytes,
                "chunk byte_len {} exceeded {max_bytes}",
                body.byte_len()
            );
            assert!(packed.len() <= 256);
        }
        assert!(
            t_4000 < std::time::Duration::from_secs(2),
            "H15: commit_chunks on 4000 items took {t_4000:?} (want < 2s; t(2000)={t_2000:?})"
        );
        // Guard against division/noise when t_2000 is tiny (< 5 ms).
        let floor = t_2000.max(std::time::Duration::from_millis(5));
        assert!(
            t_4000 < floor * 3,
            "H15: non-linear scaling: t(4000)={t_4000:?}, t(2000)={t_2000:?}"
        );
    }

    /// scale-audit L12: an item's body is copied once from `commit_chunks` to
    /// the commit entry that is sent first (the body the entry binds), and not
    /// at all from the chunk's items to the shard body. The pure functions
    /// the write path runs, in its order, counted on this thread.
    #[cfg(feature = "fault")]
    #[test]
    fn an_item_body_is_copied_once_before_the_first_send() {
        let payload = "x".repeat(200);
        let items: Vec<super::Item> = (0..4_i64)
            .map(|n| {
                let body = super::Body::new()
                    .upsert(
                        &format!("page:doc{n}"),
                        serde_json::json!({ "id": n, "title": format!("Document {n}"), "summary": payload }),
                    )
                    .upsert(
                        &format!("block:['doc{n}', 'b0']"),
                        serde_json::json!({ "doc": n, "idx": 0, "text": payload }),
                    );
                super::Item {
                    key: n,
                    item: format!("doc:{n}"),
                    tag: "project".into(),
                    rids: vec![format!("page:doc{n}"), format!("block:['doc{n}', 'b0']")],
                    body,
                    delete: false,
                }
            })
            .collect();
        let again = items.clone();
        let count = items.len() as u64;
        let max_bytes = 4 * 1024 * 1024_u32;

        let before = crate::body::body_copies();
        let chunks = super::commit_chunks(super::Body::new(), items, 256, max_bytes).unwrap();
        let commit_copies = crate::body::body_copies() - before;
        assert_eq!(chunks.len(), 1, "four items fit one entry");

        // The same items, as the chunk hands them to `fan_out`.
        let before = crate::body::body_copies();
        let mut grouped = super::group_items(again, 1, None).unwrap();
        let group = grouped.remove(&0).expect("one shard holds every item");
        for pack in super::pack_items(group, 256, max_bytes) {
            let body = super::shard_body(pack, 1, 1, true).unwrap();
            assert!(body.byte_len() > 0);
        }
        let shard_copies = crate::body::body_copies() - before;
        assert_eq!(
            (commit_copies, shard_copies),
            (count, 0),
            "copies of item bodies: from commit_chunks to the commit entry (one per item, the \
             body the entry binds), then from the chunk's items to the shard body (none)"
        );
    }

    #[test]
    fn log_rows_keep_order_and_the_previous_fence() {
        let value = serde_json::json!([
            {"id": "_repl_log:8", "fence": 4, "tag": "layout", "at": "2026-10-08T00:00:00Z", "body": {"statements": ["UPSERT row:1 SET n = 1;"], "params": {}}},
            {"id": "_repl_log:7", "fence": 3, "tag": "layout", "at": "2026-10-08T00:00:00Z", "body": {"statements": ["UPSERT row:1 SET n = 1;"], "params": {}}}
        ]);
        let entries = super::entries_from_log(&value, 2).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].lsn, 7);
        assert_eq!(entries[0].prev, 6);
        assert_eq!(entries[0].prev_fence, 2);
        assert_eq!(entries[1].prev_fence, 3);
        assert_eq!(entries[1].fence, 4);
    }

    /// review H3: a `_repl_log` row whose body is not a logged body fails the
    /// read, naming the lsn. It is never an entry with an empty body.
    #[test]
    fn a_malformed_logged_body_fails_the_read() {
        let value =
            serde_json::json!([{"id": "_repl_log:5", "fence": 1, "tag": "t", "body": "garbage"}]);
        let err = super::entries_from_log(&value, 1)
            .expect_err("a garbage body must not be an empty entry");
        let text = format!("{err:#}");
        assert!(text.contains("lsn 5"), "{text}");
        assert!(text.contains("does not parse"), "{text}");
    }

    /// review H3: a body that is missing, `null`, an empty object, or not a
    /// list of statements is not a logged body either. Only a hole, and a
    /// refill checkpoint (`base`, never replayed), carry an empty body.
    #[test]
    fn a_missing_logged_body_fails_the_read() {
        for row in [
            serde_json::json!({"id": "_repl_log:5", "fence": 1, "tag": "t"}),
            serde_json::json!({"id": "_repl_log:5", "fence": 1, "tag": "t", "body": null}),
            serde_json::json!({"id": "_repl_log:5", "fence": 1, "tag": "t", "body": {}}),
            serde_json::json!({"id": "_repl_log:5", "fence": 1, "tag": "t", "body": {"statements": "UPSERT row:1;", "params": {}}}),
        ] {
            let err = super::entries_from_log(&row, 1).expect_err(&row.to_string());
            assert!(format!("{err:#}").contains("lsn 5"), "{row}: {err:#}");
        }
        let checkpoints = serde_json::json!([
            {"id": "_repl_log:9", "fence": 3, "tag": "base", "body": {}},
            {"id": "_repl_log:4", "fence": 2, "tag": "hole", "body": {"statements": [], "params": {}}}
        ]);
        let entries = super::entries_from_log(&checkpoints, 1).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].lsn, entries[0].tag.as_str()), (4, "hole"));
        assert!(entries[0].body.is_empty());
        assert_eq!(
            (entries[1].lsn, entries[1].fence, entries[1].tag.as_str()),
            (9, 3, "base")
        );
        assert!(entries[1].body.is_empty());
        assert_eq!(entries[1].prev_fence, 2);
    }

    /// review H3: a reply that is not rows is an error, never an empty range.
    #[test]
    fn a_log_read_that_is_not_rows_fails() {
        assert!(super::entries_from_log(&serde_json::Value::Null, 0)
            .unwrap()
            .is_empty());
        assert!(super::entries_from_log(&serde_json::json!([]), 0)
            .unwrap()
            .is_empty());
        let err = super::entries_from_log(&serde_json::json!("[{ id: _repl_log:5 }]"), 0)
            .expect_err("display text is not rows");
        assert!(format!("{err:#}").contains("rows"), "{err:#}");
    }

    /// review H3: the tags a divergent copy hands to `lost` are read without a
    /// body, in lsn order, and a reply that is not rows is an error.
    #[test]
    fn tags_are_read_without_a_body() {
        let tags = super::tags_from_log(&serde_json::json!([
            {"id": "_repl_log:9", "tag": "job-b"},
            {"id": "_repl_log:8", "tag": "hole"},
            {"id": "_repl_log:7"}
        ]))
        .unwrap();
        assert_eq!(
            tags,
            vec![
                (7, "layout".to_string()),
                (8, "hole".to_string()),
                (9, "job-b".to_string())
            ]
        );
        assert!(super::tags_from_log(&serde_json::Value::Null)
            .unwrap()
            .is_empty());
        assert!(
            super::tags_from_log(&serde_json::json!("[{ id: _repl_log:5, tag: 't' }]")).is_err()
        );
    }

    /// review H3: a `_layout_commit.items[]` entry that is not an item fails
    /// the read, naming its key. It is never dropped.
    #[test]
    fn a_malformed_commit_item_fails_the_read() {
        let items = serde_json::json!([
            {"key": 1, "item": "a", "tag": "job", "rids": ["row:1"], "body": {"statements": ["UPSERT row:1;"], "params": {}}},
            {"key": 2, "item": "b", "tag": "job", "rids": ["row:2"], "body": {"statements": "garbage", "params": {}}}
        ]);
        let err =
            super::items_from(Some(&items)).expect_err("a garbage item body must not be dropped");
        let text = format!("{err:#}");
        assert!(text.contains("item 2"), "{text}");
        let err = super::items_from(Some(&serde_json::json!(["garbage"])))
            .expect_err("an entry that is not an item");
        assert!(format!("{err:#}").contains("does not parse"), "{err:#}");
        assert!(
            super::items_from(Some(&serde_json::json!("garbage"))).is_err(),
            "items that are not a list"
        );
        assert!(super::items_from(Some(&serde_json::json!([])))
            .unwrap()
            .is_empty());
    }

    /// audit D7: the queue element names the item and the log entry keeps the
    /// body, on the `_layout_item` upsert of that same commit.
    #[test]
    fn a_commit_queue_row_omits_the_body_and_the_log_still_has_it() {
        let item = sample_item(7);
        let mut deleted = sample_item(8);
        deleted.delete = true;
        let entry = super::finish_chunk(super::Body::new(), &[item.clone(), deleted]).unwrap();
        let listed = entry
            .params()
            .values()
            .find(|value| {
                value
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row.get("key").is_some()))
            })
            .expect("manifest");
        for row in listed.as_array().unwrap() {
            assert!(row.get("body").is_none(), "{row}");
        }
        assert_eq!(super::omitted_body_keys(Some(listed)), vec![7]);
        let bodies = super::item_bodies_from_entry(&entry).unwrap();
        assert_eq!(bodies.get(&7), Some(&item.body));
        assert!(bodies.get(&8).is_none(), "a delete has no shard body");
        let parsed = super::item_from(&listed.as_array().unwrap()[0]).unwrap();
        assert!(parsed.body.is_empty());
        assert_eq!(parsed.key, 7);
    }

    /// review M4: `rids` entries must be valid record ids and must not name a
    /// table starting with `_`, on both the write path and the read-back path.
    #[test]
    fn rids_must_be_valid_non_underscore_record_ids() {
        let bad = [
            "",
            "not_a_rid",
            "page:",
            ":123",
            "page:1 2",
            "page:1; DELETE _repl:state",
            "_repl_log:2",
            "_repl:state",
            "_layout:cursor",
            "_layout_rids:k",
            "_custom:1",
        ];
        for rid in bad {
            for delete in [false, true] {
                let mut item = sample_item(1);
                item.rids = vec![rid.to_string()];
                item.delete = delete;
                assert!(
                    super::push_item(super::Body::new(), &item).is_err(),
                    "push_item accepted bad rid {rid:?} (delete={delete})"
                );
                assert!(
                    super::commit_chunks(super::Body::new(), vec![item.clone()], 10, 64 * 1024)
                        .is_err(),
                    "commit_chunks accepted bad rid {rid:?} (delete={delete})"
                );
                assert!(
                    super::shard_body(vec![item], 1, 1, false).is_err(),
                    "shard_body accepted bad rid {rid:?} (delete={delete})"
                );
            }
            let row = serde_json::json!({
                "key": 1,
                "item": "a",
                "tag": "job",
                "rids": [rid],
                "body": {"statements": ["UPSERT row:1;"], "params": {}}
            });
            assert!(
                super::item_from(&row).is_err(),
                "item_from accepted bad rid {rid:?}"
            );
        }

        let good = ["page:doc1", "block:123", "heading:['doc1', 'h-2']"];
        let mut item = sample_item(2);
        item.rids = good.iter().map(|s| (*s).to_string()).collect();
        super::push_item(super::Body::new(), &item).expect("push_item accepts valid rids");
        super::commit_chunks(super::Body::new(), vec![item.clone()], 10, 64 * 1024)
            .expect("commit_chunks accepts valid rids");
        super::shard_body(vec![item], 1, 1, false).expect("shard_body accepts valid rids");
        let row = serde_json::json!({
            "key": 2,
            "item": "b",
            "tag": "job",
            "rids": good,
            "body": {"statements": ["UPSERT row:2;"], "params": {}}
        });
        let parsed = super::item_from(&row).expect("item_from accepts valid rids");
        assert_eq!(parsed.rids, good);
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
            _items: &'a [String],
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
    fn an_epoch_database_replaces_its_suffix() {
        assert_eq!(super::epoch_database("ws_1_0", 2), "ws_1_0__e2");
        assert_eq!(super::epoch_database("ws_1_0__e2", 3), "ws_1_0__e3");
        assert_eq!(super::epoch_database("a__ex", 2), "a__ex__e2");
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

//! One fenced writer. One queue per set. One entry in flight per copy.
//! Catch-up runs on the same per-copy lane as live writes, so a copy never has
//! two entries in flight and a live entry waits behind the catch-up it needs.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tokio::task::{JoinHandle, JoinSet};

use crate::body::Body;
use crate::cluster::Cluster;
#[cfg(feature = "fault")]
use crate::cluster::Fault;
use crate::guard::{ApplyReply, ApplyStatus, Entry};
use crate::hooks::Owner;
use crate::link::SendError;
use crate::store::{self, SetRow};

/// How long catch-up waits for the source copy to commit an entry the writer
/// has already issued (it can still be in flight there).
const SOURCE_WAIT: Duration = Duration::from_secs(8);

/// Claim reads of `_repl:state` that must fail before an `ack` 1 takeover
/// treats a copy as unreachable. One miss is a glitch; a down copy fails twice.
const STATE_MISS: u32 = 2;

/// A missing namespace or database is position 0, not a down copy.
fn missing_target(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}");
    text.contains("does not exist")
}

/// First read of `_repl:state` on claim. `None` is not an answer: a statement
/// error is not applied 0 (recover-5 H1). A missing database is no row.
fn state_answer(result: anyhow::Result<Option<(i64, i64, i64)>>) -> Option<(i64, i64, bool)> {
    match result {
        Ok(Some((applied, applied_fence, _))) => Some((applied, applied_fence, true)),
        Ok(None) => Some((0, 0, false)),
        Err(err) if missing_target(&err) => Some((0, 0, false)),
        Err(_) => None,
    }
}

/// `up`, `suspect`, and `draining` are still in service. `down` and `removed`
/// are step 11 and step 12: the claim does not dial them (recover-5 M3).
fn node_live(state: &str) -> bool {
    matches!(state, "up" | "suspect" | "draining")
}

/// Copies that must answer before a new writer chooses a reference.
/// `ack` 1 reads every copy (a live write may have committed on only one).
/// `ack` > 1 reads `copies − ack + 1`, so the read overlaps any acked entry.
fn read_set_need(ack: i32, copies: usize) -> usize {
    if copies == 0 {
        return 0;
    }
    if ack > 1 {
        usize::try_from(copies as i32 - ack + 1).unwrap_or(1).max(1)
    } else {
        copies
    }
}

#[derive(Clone)]
struct Seen {
    node: String,
    url: String,
    applied: i64,
    applied_fence: i64,
    pg_state: String,
    /// `false` when the copy has no `_repl:state` row yet (a database that
    /// does not exist reads as position 0; there is nothing to fence).
    /// The fence pass branches on that before building `Seen`.
    #[allow(dead_code)]
    row: bool,
}

fn confirmed_in_order(live: &[&store::CopyRow], confirmed: &HashMap<String, Seen>) -> Vec<Seen> {
    live.iter()
        .filter_map(|copy| confirmed.get(&copy.node_id).cloned())
        .collect()
}

enum CopyRead {
    /// The host accepted no connection. A paused node times out and stays
    /// unseen; a stopped node is this and does not block the other copy.
    Gone(String),
    /// Connected, and `_repl:state` did not answer this pass.
    Miss(String),
    /// No `_repl:state` row. Nothing to fence.
    Empty(Seen),
    Row {
        seen: Seen,
        fence: i64,
    },
}

enum FenceCopy {
    Confirmed(Seen),
    /// `applied_lsn` moved, or the fence write did not land. Read it again.
    Moved(String),
    /// The fence write or its re-read did not return.
    Miss,
    /// A fence higher than this writer's is already stored.
    Stopped,
}

async fn read_one(
    cluster: &Cluster,
    namespace: &str,
    database: &str,
    node: &str,
    url: &str,
    pg_state: &str,
) -> CopyRead {
    let conn = match tokio::time::timeout(crate::layout::PROBE_DIAL, cluster.conn(node, url)).await
    {
        Ok(Ok(conn)) => conn,
        Ok(Err(_)) => return CopyRead::Gone(node.to_string()),
        Err(_) => return CopyRead::Miss(node.to_string()),
    };
    let read = match tokio::time::timeout(
        crate::layout::PROBE_DIAL,
        crate::link::repl_state_row(&conn, namespace, database),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            return if refused_host(cluster, node, url).await {
                CopyRead::Gone(node.to_string())
            } else {
                CopyRead::Miss(node.to_string())
            };
        }
    };
    let seen = |applied, applied_fence, row| Seen {
        node: node.to_string(),
        url: url.to_string(),
        applied,
        applied_fence,
        pg_state: pg_state.to_string(),
        row,
    };
    match read {
        Ok(Some((applied, applied_fence, fence))) => CopyRead::Row {
            seen: seen(applied, applied_fence, true),
            fence,
        },
        Ok(None) => CopyRead::Empty(seen(0, 0, false)),
        Err(err) if missing_target(&err) => CopyRead::Empty(seen(0, 0, false)),
        Err(_) => {
            if refused_host(cluster, node, url).await {
                CopyRead::Gone(node.to_string())
            } else {
                CopyRead::Miss(node.to_string())
            }
        }
    }
}

/// The cached socket did not answer. A new dial that is refused is a stopped
/// host. A dial that connects, or does not return, is a pause: the copy stays
/// unseen so its lsn is not reused.
async fn refused_host(cluster: &Cluster, node: &str, url: &str) -> bool {
    cluster.disconnect(node).await;
    matches!(
        tokio::time::timeout(crate::layout::PROBE_DIAL, cluster.conn(node, url)).await,
        Ok(Err(_))
    )
}

async fn fence_one(
    cluster: &Cluster,
    namespace: &str,
    database: &str,
    writer_fence: i64,
    row: Seen,
) -> FenceCopy {
    let conn =
        match tokio::time::timeout(crate::layout::PROBE_DIAL, cluster.conn(&row.node, &row.url))
            .await
        {
            Ok(Ok(conn)) => conn,
            _ => return FenceCopy::Miss,
        };
    let wrote = tokio::time::timeout(
        crate::layout::PROBE_DIAL,
        crate::link::advance_fence(&conn, namespace, database, writer_fence, row.applied),
    )
    .await;
    match wrote {
        Ok(Err(err)) if missing_target(&err) => {
            return FenceCopy::Confirmed(Seen {
                row: false,
                applied: 0,
                applied_fence: 0,
                ..row
            });
        }
        Ok(Ok(())) => {}
        _ => return FenceCopy::Miss,
    }
    let read = match tokio::time::timeout(
        crate::layout::PROBE_DIAL,
        crate::link::repl_state_row(&conn, namespace, database),
    )
    .await
    {
        Ok(Ok(read)) => read,
        _ => return FenceCopy::Miss,
    };
    let Some((applied, applied_fence, fence)) = read else {
        return FenceCopy::Miss;
    };
    if fence > writer_fence {
        return FenceCopy::Stopped;
    }
    if applied != row.applied || fence != writer_fence {
        return FenceCopy::Moved(row.node);
    }
    FenceCopy::Confirmed(Seen {
        node: row.node,
        url: row.url,
        applied,
        applied_fence,
        pg_state: row.pg_state,
        row: true,
    })
}

/// Whether a shard copy is a prefix of the reference's log.
enum Prefix {
    Yes,
    /// Some lsn on the shorter log is missing or carries a different fence.
    /// Step 8 repairs the copy. The claim does not replay the reference tail.
    Divergent,
    /// The reference could not be read at all.
    ReferenceGone,
}

/// A non-shard copy compared with the candidate reference.
enum Tail {
    /// Shared fences match. A shorter copy is only behind.
    Agree,
    /// The logs could not be read. The claim does not invent a tail.
    Unreadable,
    /// Fences differ at a shared lsn. `on_candidate` means the candidate is
    /// the longer copy and is not the reference.
    Extra { on_candidate: bool, common: i64 },
}

/// The shorter log is a prefix when every lsn from 1 through `tip` is present
/// on both sides with the same fence. Applied 0 has no row to disagree.
fn same_log_prefix(reference: &BTreeMap<i64, i64>, shorter: &BTreeMap<i64, i64>, tip: i64) -> bool {
    tip == 0
        || (1..=tip).all(|lsn| {
            matches!(
                (reference.get(&lsn), shorter.get(&lsn)),
                (Some(left), Some(right)) if left == right
            )
        })
}

/// Highest `lsn` from 1 through `tip` at which both logs still carry the same
/// fence, walking from 1. A mismatch ends the prefix. `0` when lsn 1 differs.
fn common_point(left: &BTreeMap<i64, i64>, right: &BTreeMap<i64, i64>, tip: i64) -> i64 {
    let mut point = 0;
    for lsn in 1..=tip {
        match (left.get(&lsn), right.get(&lsn)) {
            (Some(a), Some(b)) if a == b => point = lsn,
            _ => break,
        }
    }
    point
}

/// Highest `(applied_lsn, applied_fence)` in the read set. On a set that is
/// not a shard, a `lagging` copy is left out while enough others answer.
/// On a shard the higher tip is valid history even when Postgres still says
/// `lagging` (recover-5 H3). `refused` and `failed` never win.
fn reference_of(ack: i32, copies: usize, read: &[Seen], shard: bool) -> Option<&Seen> {
    let need = read_set_need(ack, copies);
    let others = read
        .iter()
        .filter(|row| row.pg_state != "lagging" && !refused_or_failed(&row.pg_state))
        .count();
    let enough = if ack > 1 { others >= need } else { others > 0 };
    read.iter()
        .filter(|row| {
            if refused_or_failed(&row.pg_state) {
                return false;
            }
            shard || !enough || row.pg_state != "lagging"
        })
        .max_by_key(|row| (row.applied, row.applied_fence))
}

/// First pause between `settle_short` resend rounds. Doubles up to the probe
/// interval. The first round is sent at once.
const FIRST_RESEND: Duration = Duration::from_millis(50);

fn grow_resend_wait(wait: Duration, cap: Duration) -> Duration {
    wait.saturating_mul(2).min(cap)
}

struct CopyRt {
    url: String,
    applied: i64,
    state: String,
    /// A catch-up job is on this copy's lane. Live entries are queued behind it,
    /// so the copy is a write target while its stored state is still `lagging`.
    catching: bool,
    behind_since: Option<Instant>,
    tx: mpsc::UnboundedSender<Job>,
    /// Most entries ever in flight at once on this copy's lane.
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    peak: Arc<AtomicU32>,
    /// Last `lsn` this copy still shares with the reference. Set when the copy
    /// has an extra tail and is `failed`. A commit-set rebuild reads the log
    /// after this lsn (divergence.md step 4).
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    common: Option<i64>,
}

struct SetRt {
    row: SetRow,
    head: i64,
    head_fence: i64,
    /// Highest `_repl_log` lsn retention has range-deleted. `0` means none.
    trimmed: i64,
    /// Lsns that committed on fewer than `ack` copies and are not settled.
    /// No new lsn is issued for this set while any is (recover.md step 3).
    occupied: BTreeSet<i64>,
    /// Lsns issued and not yet resolved. A successor whose copies answer `gap`
    /// waits while an earlier lsn here may still become a hole (step 4).
    unsettled: BTreeSet<i64>,
    copies: HashMap<String, CopyRt>,
    /// Shard copies that missed the claim. No new lsn is issued until each one
    /// answers or leaves the set: the next entry would reuse a tip still on
    /// that disk (recover-5 H5).
    unseen: HashSet<String>,
    /// Owner plus layout DDL. Applied when catch-up replays a wiped copy from 1.
    schema: Vec<String>,
    /// A layout shard. Divergence on a shard stays for step 8.
    shard: bool,
    /// A layout commit set. Its extra tail's tags are reported before the
    /// snapshot removes the database (divergence.md step 4).
    commit: bool,
}

enum Job {
    /// One live entry. Shared with every target copy and the apply task; the
    /// body is never cloned after the lsn is issued.
    Entry {
        entry: Arc<Entry>,
        reply: oneshot::Sender<Result<ApplyReply, SendError>>,
    },
    /// Bring the copy to `to` from another copy's `_repl_log`.
    CatchUp(CatchUp),
}

struct CatchUp {
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    set_id: String,
    to: i64,
    /// Copy whose `_repl_log` is read: node, url, and the position this writer
    /// last saw it reach. The applied figure can be stale; an empty log read
    /// re-reads `_repl:state` before snapshot-or-wait. `None` when no other
    /// copy can serve; the job then succeeds only if the target is already at
    /// `to`.
    source: Option<(String, String, i64)>,
    writer_fence: i64,
    /// Snapshot from the reference first. A plain copy with an extra tail is
    /// rebuilt this way; a shard is not (divergence.md step 3).
    rebuild: bool,
    /// A layout shard. A missing source is replayed from the commit set.
    shard: bool,
    /// This set is a layout commit set. The rebuild reports the extra tail.
    commit: bool,
    /// Highest lsn this copy still shares with the reference.
    common: Option<i64>,
    /// Owner that receives `lost` for a commit set. A plain set passes none.
    owner: Option<Arc<dyn crate::hooks::Owner>>,
    /// Layout DDL and owner schema. Applied when this copy is at 0.
    schema: Vec<String>,
    /// Last catch-up job's `_repl_log` range reads, keyed by set. The current
    /// job replaces the previous one so the log cannot grow with every catch-up.
    #[cfg(feature = "fault")]
    reads: Arc<Mutex<HashMap<String, Vec<(i64, i64)>>>>,
    rejected: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
    reply: oneshot::Sender<anyhow::Result<i64>>,
}

type Sets = Arc<Mutex<HashMap<String, SetRt>>>;

/// Layout repairs a shard copy from the commit set. The writer does not read
/// another shard, or a divergent copy's `_repl_log` (recover.md step 8).
pub(crate) trait ShardFix: Send + Sync {
    fn refill_copy<'a>(
        &'a self,
        set_id: &'a str,
        node: &'a str,
    ) -> crate::hooks::BoxFut<'a, anyhow::Result<()>>;
    fn replay_after_cursor<'a>(
        &'a self,
        set_id: &'a str,
    ) -> crate::hooks::BoxFut<'a, anyhow::Result<()>>;
}

/// What starting and finishing a catch-up needs. Cloned into `settle_late`, so
/// a late `gap` reply can start one too.
#[derive(Clone)]
struct Mover {
    cluster: Cluster,
    sets: Sets,
    lagged_at: Arc<Mutex<HashMap<String, i64>>>,
    stopped: Arc<AtomicBool>,
    fence: i64,
    /// Last catch-up job's `_repl_log` range reads per set. Compiled only with
    /// `fault`: production never records them. Each job replaces the previous
    /// ranges for that set, so the log cannot grow with every catch-up.
    #[cfg(feature = "fault")]
    reads: Arc<Mutex<HashMap<String, Vec<(i64, i64)>>>>,
    /// Catch-up sends a copy refused with an error that is not a guard reply.
    rejected: Arc<AtomicU64>,
    /// Per `(set, node)`: recovery failures in a row and when to try again.
    /// The probe honours this; `finish` records the job's result.
    backoff: Arc<Mutex<HashMap<(String, String), (u32, Instant)>>>,
    /// Occupied-gate waiters. `settle` wakes them when an lsn leaves `occupied`.
    gate: Arc<Notify>,
    /// A lane applied (or finished trying) one entry. Catch-up waiting for an
    /// in-flight source row listens here instead of polling the log.
    applied: Arc<Notify>,
    /// `settle_short` `Job::Entry` sends per copy. Fault tests prove a gap that
    /// starts catch-up is not followed by another resend of the same entry.
    #[cfg(feature = "fault")]
    short_resends: Arc<Mutex<HashMap<String, u64>>>,
    /// Installed by `Writer::set_owner` or at start. A commit-set rebuild
    /// reads it when the job is queued.
    owner: Option<Arc<dyn crate::hooks::Owner>>,
    /// Layout hook. Empty until `Layout::open` installs it.
    fix: Arc<std::sync::Mutex<Option<std::sync::Weak<dyn ShardFix>>>>,
}

pub struct Writer {
    cluster: Cluster,
    lease: String,
    holder: String,
    fence: i64,
    lease_until: Arc<Mutex<f64>>,
    stopped: Arc<AtomicBool>,
    sets: Sets,
    renew: Option<JoinHandle<()>>,
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    sends: Arc<AtomicU64>,
    lagged_at: Arc<Mutex<HashMap<String, i64>>>,
    owner: Option<Arc<dyn Owner>>,
    mover: Mover,
    /// Occupied-gate waits that actually slept on `Notify`. Fault tests prove
    /// waiters are not polling every 20 ms.
    #[cfg(feature = "fault")]
    gate_waits: Arc<AtomicU64>,
}

pub(crate) fn transport(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<SendError>()
            .is_some_and(SendError::is_transport)
    })
}

/// How a copy answered one entry.
enum Reply {
    Committed,
    /// Transport, resource, or `gap`: the same entry can still land.
    Resend,
    /// The copy rejected the body itself.
    Refused(anyhow::Error),
    /// `divergent` and other guard replies: repaired elsewhere (step 7).
    Out,
    Fenced,
}

fn classify(result: &Result<ApplyReply, SendError>) -> Reply {
    match result {
        Ok(reply) => match reply.status {
            ApplyStatus::Ok | ApplyStatus::Already => Reply::Committed,
            ApplyStatus::Fenced => Reply::Fenced,
            ApplyStatus::Gap { .. } => Reply::Resend,
            ApplyStatus::Divergent => Reply::Out,
        },
        Err(SendError::Transport(_) | SendError::Resource(_)) => Reply::Resend,
        Err(SendError::Body(err)) => Reply::Refused(anyhow::anyhow!("{err:#}")),
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(task) = self.renew.take() {
            task.abort();
        }
    }
}

impl Writer {
    pub(crate) async fn start(
        cluster: Cluster,
        set_id: &str,
        holder: &str,
        fence: i64,
        lease_until: f64,
        owner: Option<Arc<dyn crate::hooks::Owner>>,
    ) -> anyhow::Result<Self> {
        let set = store::load_set(cluster.pool(), set_id).await?;
        let lease = set.lease.clone();
        let sends = Arc::new(AtomicU64::new(0));
        let sets: Sets = Arc::new(Mutex::new(HashMap::new()));
        let lease_until = Arc::new(Mutex::new(lease_until));
        let stopped = Arc::new(AtomicBool::new(false));
        let lagged_at = Arc::new(Mutex::new(HashMap::new()));
        let renew = spawn_renew(
            cluster.clone(),
            lease.clone(),
            holder.to_string(),
            Arc::clone(&lease_until),
            Arc::clone(&stopped),
        );
        let gate = Arc::new(Notify::new());
        let applied = Arc::new(Notify::new());
        let mover = Mover {
            cluster: cluster.clone(),
            sets: Arc::clone(&sets),
            lagged_at: Arc::clone(&lagged_at),
            stopped: Arc::clone(&stopped),
            fence,
            #[cfg(feature = "fault")]
            reads: Arc::new(Mutex::new(HashMap::new())),
            rejected: Arc::new(AtomicU64::new(0)),
            backoff: Arc::new(Mutex::new(HashMap::new())),
            gate,
            applied,
            #[cfg(feature = "fault")]
            short_resends: Arc::new(Mutex::new(HashMap::new())),
            owner: owner.clone(),
            fix: Arc::new(std::sync::Mutex::new(None)),
        };
        let writer = Self {
            cluster,
            lease,
            holder: holder.to_string(),
            fence,
            lease_until,
            stopped,
            sets,
            renew: Some(renew),
            sends,
            lagged_at,
            owner,
            mover,
            #[cfg(feature = "fault")]
            gate_waits: Arc::new(AtomicU64::new(0)),
        };
        writer.load_set(set).await?;
        Ok(writer)
    }

    /// Another set on this writer's lease. Shard sets share the commit set's lease.
    pub(crate) async fn attach(&self, set_id: &str) -> anyhow::Result<()> {
        if self.sets.lock().await.contains_key(set_id) {
            return Ok(());
        }
        let set = store::load_set(self.cluster.pool(), set_id).await?;
        if set.lease != self.lease {
            anyhow::bail!("set lease does not match this writer");
        }
        self.load_set(set).await
    }

    /// Read the read set, store this writer's fence there, then choose the
    /// reference. A copy behind the reference is caught up before this returns,
    /// so no new lsn is issued first. Fewer answers than the read set needs,
    /// and this waits: the set's writes cannot start.
    async fn load_set(&self, set: SetRow) -> anyhow::Result<()> {
        let set_id = set.set_id.clone();
        let copies = store::load_copies(self.cluster.pool(), &set_id).await?;
        let (read, gone) = if copies.is_empty() {
            (Vec::new(), HashSet::new())
        } else {
            self.fence_read_set(&set, &copies).await?
        };
        let shard = crate::layout::is_shard_set(self.cluster.pool(), &set_id).await?;
        let commit = crate::layout::is_commit_set(self.cluster.pool(), &set_id).await?;
        let (reference, extras) = self.elect_reference(&set, copies.len(), &read, shard).await;
        let (mut head, mut head_fence) = reference
            .map(|row| (row.applied, row.applied_fence))
            .unwrap_or((0, 0));
        // A shard copy that missed the claim may already hold the next lsn.
        // It stays unseen until it answers; the write path will not reuse it (H5).
        let unseen = if shard {
            copies
                .iter()
                .filter(|copy| {
                    node_live(&copy.node_state)
                        && !refused_or_failed(&copy.state)
                        && !gone.contains(&copy.node_id)
                        && !read.iter().any(|row| row.node == copy.node_id)
                })
                .map(|copy| copy.node_id.clone())
                .collect()
        } else {
            HashSet::new()
        };
        let read_applied: HashMap<String, (i64, i64)> = read
            .iter()
            .map(|row| (row.node.clone(), (row.applied, row.applied_fence)))
            .collect();
        let mut copy_rt = HashMap::new();
        for copy in &copies {
            let (applied, _) = read_applied
                .get(&copy.node_id)
                .copied()
                .unwrap_or((copy.applied_lsn, 0));
            let (tx, rx) = mpsc::unbounded_channel();
            let inflight = Arc::new(AtomicU32::new(0));
            let peak = Arc::new(AtomicU32::new(0));
            spawn_lane(
                self.cluster.clone(),
                set.namespace.clone(),
                set.database.clone(),
                copy.node_id.clone(),
                copy.url.clone(),
                copy_slot(&set_id, &copy.node_id),
                rx,
                Arc::clone(&self.sends),
                inflight,
                Arc::clone(&peak),
                Arc::clone(&self.mover.applied),
            );
            copy_rt.insert(
                copy.node_id.clone(),
                CopyRt {
                    url: copy.url.clone(),
                    applied,
                    state: copy.state.clone(),
                    catching: false,
                    behind_since: None,
                    tx,
                    peak,
                    common: None,
                },
            );
        }
        for node in &gone {
            if let Some(copy) = copy_rt.get_mut(node) {
                if !refused_or_failed(&copy.state) {
                    copy.state = "lagging".to_string();
                }
            }
        }
        self.sets.lock().await.insert(
            set_id.clone(),
            SetRt {
                row: set.clone(),
                head,
                head_fence,
                trimmed: 0,
                occupied: BTreeSet::new(),
                unsettled: BTreeSet::new(),
                copies: copy_rt,
                unseen,
                schema: Vec::new(),
                shard,
                commit,
            },
        );
        // A copy at the chosen head is a live target again, even if the
        // previous writer left it `lagging` after a lost reply (H4). Done
        // before the fill so catch-up reads that copy, not a lower `in_sync`.
        self.promote_at_head(&set_id, &read, head, head_fence).await;
        self.quarantine_divergent_tips(&set_id, &read, head, head_fence)
            .await;
        for (node, common) in &extras {
            self.fail_copy_at(&set_id, node, Some(*common)).await;
        }
        if !shard {
            for (node, _) in &extras {
                self.mover.rebuild(&set_id, node).await?;
            }
        }
        let mut fill_failed = false;
        for row in &read {
            if row.applied >= head || refused_or_failed(&row.pg_state) {
                continue;
            }
            let state = self
                .copy_state(&set_id, &row.node)
                .await
                .unwrap_or_default();
            if refused_or_failed(&state) {
                continue;
            }
            if shard {
                match self.prefix_of(&set, reference, row).await {
                    // Repaired from the commit set (step 8), not from the log.
                    // `failed` keeps the probe from replaying the reference tail.
                    Prefix::Divergent => {
                        self.fail_copy(&set_id, &row.node).await;
                        continue;
                    }
                    Prefix::ReferenceGone => {
                        fill_failed = true;
                        break;
                    }
                    Prefix::Yes => {}
                }
            }
            // The reference is the log this fill reads. A later gap has no
            // chosen reference and picks its own source (M2).
            let from = reference.map(|seen| (seen.node.clone(), seen.url.clone(), seen.applied));
            if self.catch_up_copy(&set_id, &row.node, from).await.is_err() {
                if !shard {
                    // The recheck retries a copy the first pass left behind.
                    // A claim does not return until that copy is at the head (M4).
                    continue;
                }
                // Whose failure is it? A live reference keeps its tip: the
                // copy being filled is left `lagging` and the probe retries
                // (N1). Only a reference that stopped answering abandons the
                // tip: continue from the remaining copies and leave replay
                // from `_layout_commit` to step 8.
                let gone = match reference {
                    Some(seen) => !self.answers(&set, seen).await,
                    None => true,
                };
                if gone {
                    fill_failed = true;
                    break;
                }
            }
        }
        if fill_failed {
            let chosen = reference.map(|row| row.node.as_str());
            let fallback = read
                .iter()
                .filter(|row| {
                    chosen != Some(row.node.as_str()) && !refused_or_failed(&row.pg_state)
                })
                .max_by_key(|row| (row.applied, row.applied_fence));
            (head, head_fence) = fallback
                .map(|row| (row.applied, row.applied_fence))
                .unwrap_or((0, 0));
            {
                let mut sets = self.sets.lock().await;
                if let Some(rt) = sets.get_mut(&set_id) {
                    rt.head = head;
                    rt.head_fence = head_fence;
                }
            }
            if let Some(abandoned) = chosen {
                self.restore_abandoned(&set_id, &read, head, head_fence, abandoned)
                    .await;
            }
            self.promote_at_head(&set_id, &read, head, head_fence).await;
        }
        // The snapshot can be stale by the time the first pass finishes, and a
        // failed fill used to return with that copy still behind. Read the
        // stable read set again and catch up anyone still short of the head (M4).
        self.recheck_fill(&set_id, &set, &read, reference, shard, head, head_fence)
            .await?;
        // Both databases are gone. The owner restores a commit set; a shard
        // is refilled from that set and does not call the owner (step 8).
        if commit && !read.is_empty() && read.iter().all(|row| !row.row) {
            if let Some(owner) = &self.owner {
                owner.rebuild(&set_id).await?;
            }
        }
        // After the fill, so catch-up still reads the log it needs.
        self.mover.retain_scheduled(&set_id).await;
        Ok(())
    }

    /// One more pass over the read set the fence just confirmed. A copy that is
    /// not `refused` or `failed` and whose live `applied_lsn` is still below
    /// `head` is caught up before the claim returns. A shard whose reference
    /// still answers keeps that head when the copy itself will not take the
    /// fill (N1). A read that does not return is not proof the copy is behind.
    async fn recheck_fill(
        &self,
        set_id: &str,
        set: &SetRow,
        read: &[Seen],
        reference: Option<&Seen>,
        shard: bool,
        head: i64,
        head_fence: i64,
    ) -> anyhow::Result<()> {
        let mut source = None;
        for row in read {
            if row.applied != head || row.applied_fence != head_fence {
                continue;
            }
            if refused_or_failed(&row.pg_state) {
                continue;
            }
            let state = self.copy_state(set_id, &row.node).await.unwrap_or_default();
            if refused_or_failed(&state) {
                continue;
            }
            source = Some(row);
            break;
        }
        let source = source.or(reference);
        let from = source.map(|seen| (seen.node.clone(), seen.url.clone(), seen.applied));
        for row in read {
            if !self.needs_fill(set_id, set, row, head).await? {
                continue;
            }
            if shard {
                let behind = self
                    .live_seen(set, row)
                    .await
                    .unwrap_or_else(|| row.clone());
                match self.prefix_of(set, source, &behind).await {
                    Prefix::Divergent => {
                        self.fail_copy(set_id, &row.node).await;
                        continue;
                    }
                    Prefix::ReferenceGone => anyhow::bail!("unseen copy"),
                    Prefix::Yes => {}
                }
            }
            if let Err(err) = self.catch_up_copy(set_id, &row.node, from.clone()).await {
                if shard && self.reference_answers(set, source).await {
                    continue;
                }
                return Err(err);
            }
        }
        for row in read {
            let Some(applied) = self.live_applied(set_id, set, row).await? else {
                continue;
            };
            if applied >= head {
                continue;
            }
            if shard && self.reference_answers(set, source).await {
                continue;
            }
            anyhow::bail!("{} is still behind the head", row.node);
        }
        Ok(())
    }

    async fn reference_answers(&self, set: &SetRow, source: Option<&Seen>) -> bool {
        match source {
            Some(seen) => self.answers(set, seen).await,
            None => false,
        }
    }

    /// `true` when this read-set copy is not `refused` or `failed` and is still
    /// short of `head`. A timed-out re-read falls back to the fence snapshot.
    async fn needs_fill(
        &self,
        set_id: &str,
        set: &SetRow,
        row: &Seen,
        head: i64,
    ) -> anyhow::Result<bool> {
        let state = self.copy_state(set_id, &row.node).await.unwrap_or_default();
        if refused_or_failed(&row.pg_state) || refused_or_failed(&state) {
            return Ok(false);
        }
        match self.live_applied(set_id, set, row).await? {
            Some(applied) => Ok(applied < head),
            None => Ok(row.applied < head),
        }
    }

    /// The copy's live `applied_lsn`, or `None` when it is `refused` or
    /// `failed` or the re-read does not return.
    async fn live_applied(
        &self,
        set_id: &str,
        set: &SetRow,
        row: &Seen,
    ) -> anyhow::Result<Option<i64>> {
        let state = self.copy_state(set_id, &row.node).await.unwrap_or_default();
        if refused_or_failed(&row.pg_state) || refused_or_failed(&state) {
            return Ok(None);
        }
        let Some(conn) = self.dial(&row.node, &row.url).await else {
            return Ok(None);
        };
        let Some(read) = self.state_row(&conn, &set.namespace, &set.database).await else {
            return Ok(None);
        };
        Ok(state_answer(read).map(|(applied, _, _)| applied))
    }

    /// The copy's live position, for a prefix check against the reference.
    async fn live_seen(&self, set: &SetRow, row: &Seen) -> Option<Seen> {
        let conn = self.dial(&row.node, &row.url).await?;
        let read = self.state_row(&conn, &set.namespace, &set.database).await?;
        let (applied, applied_fence, present) = state_answer(read)?;
        Some(Seen {
            applied,
            applied_fence,
            row: present,
            ..row.clone()
        })
    }

    /// Copies in the read set that hold `(head, head_fence)` are `in_sync`
    /// again. The fence must match: a copy at the head lsn with a different
    /// fence holds a divergent tip and is quarantined instead (N3).
    async fn promote_at_head(&self, set_id: &str, read: &[Seen], head: i64, head_fence: i64) {
        let mut nodes = Vec::new();
        {
            let mut sets = self.sets.lock().await;
            let Some(rt) = sets.get_mut(set_id) else {
                return;
            };
            for row in read {
                if (row.applied, row.applied_fence) != (head, head_fence)
                    || refused_or_failed(&row.pg_state)
                {
                    continue;
                }
                let Some(copy) = rt.copies.get_mut(&row.node) else {
                    continue;
                };
                if copy.state == "in_sync" {
                    continue;
                }
                copy.state = "in_sync".to_string();
                copy.behind_since = None;
                nodes.push(row.node.clone());
            }
        }
        for node in nodes {
            let _ = store::set_copy_state(self.cluster.pool(), set_id, &node, "in_sync").await;
        }
    }

    /// The copy is not a target and not a catch-up source until step 8 refills it.
    async fn fail_copy(&self, set_id: &str, node: &str) {
        self.fail_copy_at(set_id, node, None).await;
    }

    /// `failed`, and the common point when this copy's log has an extra tail.
    async fn fail_copy_at(&self, set_id: &str, node: &str, common: Option<i64>) {
        fail_at(&self.cluster, &self.sets, set_id, node, common).await;
    }

    /// On a set that is not a shard, a copy whose log is not a prefix of the
    /// highest tip is an extra tail: it does not become the reference, and
    /// the reference does not gain its entries. A longer tip that disagrees
    /// on a shared fence is the tail. A same-length tip with a lower fence is
    /// the tail. A shorter log with the same fences is only behind.
    async fn elect_reference<'a>(
        &self,
        set: &SetRow,
        copies: usize,
        read: &'a [Seen],
        shard: bool,
    ) -> (Option<&'a Seen>, Vec<(String, i64)>) {
        if shard {
            return (reference_of(set.ack, copies, read, true), Vec::new());
        }
        let mut banned = HashSet::new();
        let mut extras = Vec::new();
        loop {
            let eligible: Vec<Seen> = read
                .iter()
                .filter(|row| !banned.contains(&row.node))
                .cloned()
                .collect();
            let Some(node) =
                reference_of(set.ack, copies, &eligible, false).map(|row| row.node.clone())
            else {
                return (None, extras);
            };
            let candidate = read.iter().find(|row| row.node == node).expect("candidate");
            let mut reject: Option<i64> = None;
            let mut pending = Vec::new();
            for other in read {
                if other.node == candidate.node
                    || banned.contains(&other.node)
                    || refused_or_failed(&other.pg_state)
                {
                    continue;
                }
                match self.tail_of(set, candidate, other).await {
                    Tail::Agree | Tail::Unreadable => {}
                    Tail::Extra {
                        on_candidate,
                        common,
                    } => {
                        if on_candidate {
                            reject = Some(common);
                            break;
                        }
                        pending.push((other.node.clone(), common));
                    }
                }
            }
            if let Some(common) = reject {
                banned.insert(candidate.node.clone());
                extras.push((candidate.node.clone(), common));
                continue;
            }
            for (node, common) in pending {
                banned.insert(node.clone());
                extras.push((node, common));
            }
            let candidate = read.iter().find(|row| row.node == node).expect("candidate");
            return (Some(candidate), extras);
        }
    }

    /// `other` against `candidate`. A disagreement through the shorter tip is
    /// an extra tail: on the candidate when it is strictly longer, otherwise
    /// on `other`.
    async fn tail_of(&self, set: &SetRow, candidate: &Seen, other: &Seen) -> Tail {
        let tip = candidate.applied.min(other.applied);
        if tip == 0 {
            return Tail::Agree;
        }
        let Ok(left) = self.fences_through(set, candidate, tip).await else {
            return Tail::Unreadable;
        };
        let Ok(right) = self.fences_through(set, other, tip).await else {
            return Tail::Unreadable;
        };
        let common = common_point(&left, &right, tip);
        if common == tip {
            Tail::Agree
        } else {
            Tail::Extra {
                on_candidate: candidate.applied > other.applied,
                common,
            }
        }
    }

    /// A read-set copy at the head lsn but under a different fence holds a
    /// divergent tip. It is not a target and not a catch-up source: `failed`,
    /// until step 7 (step 8 for a shard) repairs it (N3).
    async fn quarantine_divergent_tips(
        &self,
        set_id: &str,
        read: &[Seen],
        head: i64,
        head_fence: i64,
    ) {
        let mut nodes = Vec::new();
        {
            let mut sets = self.sets.lock().await;
            let Some(rt) = sets.get_mut(set_id) else {
                return;
            };
            for row in read {
                if row.applied != head
                    || row.applied_fence == head_fence
                    || refused_or_failed(&row.pg_state)
                {
                    continue;
                }
                let Some(copy) = rt.copies.get_mut(&row.node) else {
                    continue;
                };
                if copy.state == "failed" {
                    continue;
                }
                copy.state = "failed".to_string();
                nodes.push(row.node.clone());
            }
        }
        for node in nodes {
            let _ = store::set_copy_state(self.cluster.pool(), set_id, &node, "failed").await;
        }
    }

    /// After a shard fallback, a copy that still holds the abandoned tip is
    /// divergent with the history the new writer is about to write: `failed`,
    /// so the probe and the readers leave it for step 8 instead of flapping
    /// it `in_sync` on a no-op catch-up (N2). The dead reference that merely
    /// ties the new head is `lagging`, not a write target.
    async fn restore_abandoned(
        &self,
        set_id: &str,
        read: &[Seen],
        head: i64,
        head_fence: i64,
        abandoned: &str,
    ) {
        let mut nodes = Vec::new();
        {
            let mut sets = self.sets.lock().await;
            let Some(rt) = sets.get_mut(set_id) else {
                return;
            };
            for row in read {
                if refused_or_failed(&row.pg_state) {
                    continue;
                }
                let divergent =
                    row.applied > head || (row.applied == head && row.applied_fence != head_fence);
                let state = if divergent {
                    "failed"
                } else if row.node == abandoned && row.applied == head {
                    "lagging"
                } else {
                    continue;
                };
                let Some(copy) = rt.copies.get_mut(&row.node) else {
                    continue;
                };
                if copy.state == state {
                    continue;
                }
                copy.state = state.to_string();
                nodes.push((row.node.clone(), state));
            }
        }
        for (node, state) in nodes {
            let _ = store::set_copy_state(self.cluster.pool(), set_id, &node, state).await;
        }
    }

    pub(crate) async fn is_unseen(&self, set_id: &str, node: &str) -> bool {
        self.sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| set.unseen.contains(node))
    }

    async fn has_unseen(&self, set_id: &str) -> bool {
        self.sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| !set.unseen.is_empty())
    }

    /// Read every shard copy that missed the claim. When one is still ahead,
    /// it becomes the reference and the others catch up before any new lsn.
    /// A copy that still does not answer stays unseen and the write is not issued.
    async fn admit_unseen(&self, set_id: &str) -> anyhow::Result<()> {
        let (unseen, row, urls) = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return Ok(());
            };
            if set.unseen.is_empty() {
                return Ok(());
            }
            let urls = set
                .copies
                .iter()
                .map(|(node, copy)| (node.clone(), copy.url.clone()))
                .collect::<HashMap<_, _>>();
            (set.unseen.clone(), set.row.clone(), urls)
        };
        let members = store::load_copies(self.cluster.pool(), set_id).await?;
        let mut blocked = Vec::new();
        let mut answered = Vec::new();
        for node in &unseen {
            let Some(member) = members.iter().find(|copy| copy.node_id == *node) else {
                continue;
            };
            if !node_live(&member.node_state) || refused_or_failed(&member.state) {
                continue;
            }
            let Some(url) = urls.get(node) else {
                blocked.push(node.clone());
                continue;
            };
            let Some(conn) = self.dial(node, url).await else {
                blocked.push(node.clone());
                continue;
            };
            let Some(read) = self.state_row(&conn, &row.namespace, &row.database).await else {
                if refused_host(&self.cluster, node, url).await {
                    continue;
                }
                blocked.push(node.clone());
                continue;
            };
            let Some((applied, applied_fence, _)) = state_answer(read) else {
                if refused_host(&self.cluster, node, url).await {
                    continue;
                }
                blocked.push(node.clone());
                continue;
            };
            answered.push(Seen {
                node: node.clone(),
                url: url.clone(),
                applied,
                applied_fence,
                pg_state: member.state.clone(),
                row: true,
            });
        }
        if !blocked.is_empty() {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.unseen = blocked.into_iter().collect();
            }
            anyhow::bail!("unseen copy");
        }
        for member in &members {
            if refused_or_failed(&member.state)
                || answered.iter().any(|row| row.node == member.node_id)
            {
                continue;
            }
            let Some(url) = urls.get(&member.node_id) else {
                continue;
            };
            let Some(conn) = self.dial(&member.node_id, url).await else {
                continue;
            };
            let Some(read) = self.state_row(&conn, &row.namespace, &row.database).await else {
                continue;
            };
            let Some((applied, applied_fence, _)) = state_answer(read) else {
                continue;
            };
            answered.push(Seen {
                node: member.node_id.clone(),
                url: url.clone(),
                applied,
                applied_fence,
                pg_state: member.state.clone(),
                row: true,
            });
        }
        // A shard keeps the head the claim chose. An unseen copy that is ahead,
        // or at that head under another fence, is not the reference: the next
        // entry is sent, the guard answers `divergent`, and the copy is
        // refilled from the commit set. A copy that is only behind is caught up.
        let shard = {
            let sets = self.sets.lock().await;
            sets.get(set_id).is_some_and(|set| set.shard)
        };
        if shard {
            let (head, head_fence) = {
                let sets = self.sets.lock().await;
                sets.get(set_id)
                    .map(|set| (set.head, set.head_fence))
                    .unwrap_or((0, 0))
            };
            let reference = answered.iter().find(|seen| {
                seen.applied == head
                    && seen.applied_fence == head_fence
                    && !refused_or_failed(&seen.pg_state)
            });
            for seen in &answered {
                if refused_or_failed(&seen.pg_state) {
                    continue;
                }
                let state = self
                    .copy_state(set_id, &seen.node)
                    .await
                    .unwrap_or_default();
                if refused_or_failed(&state) {
                    continue;
                }
                if seen.applied > head || (seen.applied == head && seen.applied_fence != head_fence)
                {
                    continue;
                }
                if seen.applied >= head {
                    continue;
                }
                let from = reference
                    .filter(|src| src.node != seen.node)
                    .map(|src| (src.node.clone(), src.url.clone(), src.applied));
                match self.prefix_of(&row, reference, seen).await {
                    Prefix::Yes => self.catch_up_copy(set_id, &seen.node, from).await?,
                    Prefix::Divergent => {
                        self.mover.refill_shard(set_id, &seen.node).await?;
                    }
                    Prefix::ReferenceGone => anyhow::bail!("unseen copy"),
                }
            }
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.unseen.clear();
            }
            return Ok(());
        }
        let reference = reference_of(row.ack, members.len().max(answered.len()), &answered, true);
        let (head, head_fence) = {
            let sets = self.sets.lock().await;
            let current = sets
                .get(set_id)
                .map(|set| (set.head, set.head_fence))
                .unwrap_or((0, 0));
            reference
                .map(|row| (row.applied, row.applied_fence))
                .unwrap_or(current)
        };
        {
            let mut sets = self.sets.lock().await;
            let Some(set) = sets.get_mut(set_id) else {
                return Ok(());
            };
            set.head = head;
            set.head_fence = head_fence;
            for row in &answered {
                if let Some(copy) = set.copies.get_mut(&row.node) {
                    copy.applied = row.applied;
                }
            }
        }
        self.promote_at_head(set_id, &answered, head, head_fence)
            .await;
        self.quarantine_divergent_tips(set_id, &answered, head, head_fence)
            .await;
        for behind in &answered {
            if behind.applied >= head || refused_or_failed(&behind.pg_state) {
                continue;
            }
            let state = self
                .sets
                .lock()
                .await
                .get(set_id)
                .and_then(|set| set.copies.get(&behind.node))
                .map(|copy| copy.state.clone())
                .unwrap_or_default();
            if refused_or_failed(&state) {
                continue;
            }
            let from = reference.map(|seen| (seen.node.clone(), seen.url.clone(), seen.applied));
            // Ahead of the head, or the same lsn under another fence: the log
            // is not a prefix. Refill from the commit set. Do not read it.
            if behind.applied > head
                || (behind.applied == head && behind.applied_fence != head_fence)
            {
                self.mover.refill_shard(set_id, &behind.node).await?;
                continue;
            }
            match self.prefix_of(&row, reference, behind).await {
                Prefix::Yes => self.catch_up_copy(set_id, &behind.node, from).await?,
                // A different history below the tip is step 8. Leave it out of
                // the next entry; the copies that share the reference still move.
                Prefix::Divergent => {
                    self.mover.refill_shard(set_id, &behind.node).await?;
                }
                Prefix::ReferenceGone => anyhow::bail!("unseen copy"),
            }
        }
        let mut sets = self.sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            set.unseen.clear();
        }
        Ok(())
    }

    /// Answers, then the fence write, then a re-read. Reads run together, then
    /// the fence writes, then the re-reads. A copy whose `applied_lsn` moved is
    /// read again on the next pass, without a sleep and without fencing the
    /// copies that already show this fence at the same `applied_lsn` (L1).
    ///
    /// `ack` 1 (takeover only) retries a copy that missed a pass. A copy is
    /// unreachable after `STATE_MISS` failures, and only once someone else
    /// answered: a down node does not block, a one-shot miss does not drop
    /// the acked tip. Live writes still return on one commit.
    ///
    /// A node Postgres already calls `down` or `removed` is not read. Each
    /// state read is bounded by the probe's connect timeout; past that the
    /// copy is not an answer for this pass (recover-5 M3).
    async fn fence_read_set(
        &self,
        set: &SetRow,
        copies: &[store::CopyRow],
    ) -> anyhow::Result<(Vec<Seen>, HashSet<String>)> {
        let live: Vec<&store::CopyRow> = copies
            .iter()
            .filter(|copy| node_live(&copy.node_state))
            .collect();
        if live.is_empty() {
            return Ok((Vec::new(), HashSet::new()));
        }
        let mut misses: HashMap<String, u32> = HashMap::new();
        let mut gone: HashSet<String> = HashSet::new();
        let mut confirmed: HashMap<String, Seen> = HashMap::new();
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            let pending: Vec<&store::CopyRow> = live
                .iter()
                .copied()
                .filter(|copy| {
                    !confirmed.contains_key(&copy.node_id) && !gone.contains(&copy.node_id)
                })
                .collect();
            if pending.is_empty() {
                return Ok((confirmed_in_order(&live, &confirmed), gone));
            }
            let mut to_fence = Vec::new();
            for answer in self.read_copies(set, &pending).await {
                match answer {
                    CopyRead::Gone(node) => {
                        let n = misses.entry(node.clone()).or_insert(0);
                        *n += 1;
                        if *n >= STATE_MISS {
                            gone.insert(node);
                        }
                    }
                    CopyRead::Miss(node) => {
                        *misses.entry(node).or_insert(0) += 1;
                    }
                    CopyRead::Empty(seen) => {
                        misses.remove(&seen.node);
                        confirmed.insert(seen.node.clone(), seen);
                    }
                    CopyRead::Row { seen, fence } => {
                        misses.remove(&seen.node);
                        if fence > self.fence {
                            self.stopped.store(true, Ordering::Relaxed);
                            anyhow::bail!("fenced");
                        }
                        if fence == self.fence {
                            confirmed.insert(seen.node.clone(), seen);
                        } else {
                            to_fence.push(seen);
                        }
                    }
                }
            }
            let mut moved = false;
            let mut retry = false;
            for outcome in self.fence_copies(set, to_fence).await {
                match outcome {
                    FenceCopy::Confirmed(seen) => {
                        misses.remove(&seen.node);
                        confirmed.insert(seen.node.clone(), seen);
                    }
                    FenceCopy::Moved(node) => {
                        misses.remove(&node);
                        moved = true;
                    }
                    // A fence write that does not return is retried. It is not
                    // two state-read misses, so an `ack` 1 claim does not drop
                    // the copy.
                    FenceCopy::Miss => retry = true,
                    FenceCopy::Stopped => {
                        self.stopped.store(true, Ordering::Relaxed);
                        anyhow::bail!("fenced");
                    }
                }
            }
            let any_answer = !confirmed.is_empty() || moved;
            let unreachable = if any_answer {
                live.iter()
                    .filter(|copy| {
                        gone.contains(&copy.node_id)
                            || (!confirmed.contains_key(&copy.node_id)
                                && misses.get(&copy.node_id).copied().unwrap_or(0) >= STATE_MISS)
                    })
                    .count()
            } else {
                0
            };
            let need = if set.ack > 1 {
                read_set_need(set.ack, live.len())
            } else {
                live.len().saturating_sub(unreachable)
            };
            if !moved && !retry && confirmed.len() >= need {
                return Ok((confirmed_in_order(&live, &confirmed), gone));
            }
            if !moved {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// One parallel pass of `_repl:state` reads.
    async fn read_copies(&self, set: &SetRow, copies: &[&store::CopyRow]) -> Vec<CopyRead> {
        let mut pending = FuturesUnordered::new();
        for copy in copies {
            let cluster = self.cluster.clone();
            let namespace = set.namespace.clone();
            let database = set.database.clone();
            let node = copy.node_id.clone();
            let url = copy.url.clone();
            let pg_state = copy.state.clone();
            pending.push(async move {
                read_one(&cluster, &namespace, &database, &node, &url, &pg_state).await
            });
        }
        let mut out = Vec::with_capacity(pending.len());
        while let Some(answer) = pending.next().await {
            out.push(answer);
        }
        out
    }

    /// Fence writes for this pass, then the re-read of each of them, together.
    async fn fence_copies(&self, set: &SetRow, rows: Vec<Seen>) -> Vec<FenceCopy> {
        let mut pending = FuturesUnordered::new();
        for row in rows {
            let cluster = self.cluster.clone();
            let namespace = set.namespace.clone();
            let database = set.database.clone();
            let fence = self.fence;
            pending
                .push(async move { fence_one(&cluster, &namespace, &database, fence, row).await });
        }
        let mut out = Vec::with_capacity(pending.len());
        while let Some(outcome) = pending.next().await {
            out.push(outcome);
        }
        out
    }

    /// The cached socket, or nothing if the dial does not return within the
    /// probe's connect timeout.
    async fn dial(&self, node: &str, url: &str) -> Option<std::sync::Arc<crate::link::Conn>> {
        match tokio::time::timeout(crate::layout::PROBE_DIAL, self.cluster.conn(node, url)).await {
            Ok(Ok(conn)) => Some(conn),
            _ => None,
        }
    }

    /// One `_repl:state` read. `None` when it does not return within the
    /// probe's connect timeout: the copy is not an answer for this pass.
    async fn state_row(
        &self,
        conn: &crate::link::Conn,
        namespace: &str,
        database: &str,
    ) -> Option<anyhow::Result<Option<(i64, i64, i64)>>> {
        match tokio::time::timeout(
            crate::layout::PROBE_DIAL,
            crate::link::repl_state_row(conn, namespace, database),
        )
        .await
        {
            Ok(result) => Some(result),
            Err(_) => None,
        }
    }

    /// A shard copy is only behind when every lsn it holds carries the same
    /// fence on the reference. One matching tip is not enough (recover-5 M1).
    /// A missing row or a different fence is divergence (step 8). A reference
    /// that cannot be read is not "not a prefix": the claim falls back instead
    /// of keeping a head it cannot serve (recover-5 N4). A shorter copy that
    /// cannot be read is not a prefix either.
    async fn prefix_of(&self, set: &SetRow, reference: Option<&Seen>, behind: &Seen) -> Prefix {
        if behind.applied == 0 {
            return Prefix::Yes;
        }
        let Some(reference) = reference else {
            return Prefix::ReferenceGone;
        };
        let Ok(reference_fences) = self.fences_through(set, reference, behind.applied).await else {
            return Prefix::ReferenceGone;
        };
        let Ok(shorter_fences) = self.fences_through(set, behind, behind.applied).await else {
            return Prefix::Divergent;
        };
        if same_log_prefix(&reference_fences, &shorter_fences, behind.applied) {
            Prefix::Yes
        } else {
            Prefix::Divergent
        }
    }

    /// One range read of `_repl_log` from 1 through `tip` on this copy.
    async fn fences_through(
        &self,
        set: &SetRow,
        copy: &Seen,
        tip: i64,
    ) -> anyhow::Result<BTreeMap<i64, i64>> {
        let conn = self.cluster.conn(&copy.node, &copy.url).await?;
        crate::link::log_fences(&conn, &set.namespace, &set.database, 1, tip).await
    }

    /// One state read on the reference after a failed shard fill. The
    /// reference going quiet is what abandons its tip; when it still answers,
    /// the copy being filled was the problem and the head stays (recover-5 N1).
    async fn answers(&self, set: &SetRow, row: &Seen) -> bool {
        let Ok(conn) = self.cluster.conn(&row.node, &row.url).await else {
            return false;
        };
        state_answer(crate::link::repl_state_row(&conn, &set.namespace, &set.database).await)
            .is_some()
    }

    pub(crate) async fn head(&self, set_id: &str) -> i64 {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.head)
            .unwrap_or(0)
    }

    pub(crate) async fn has_in_sync(&self, set_id: &str) -> bool {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.copies.values().any(|copy| copy.state == "in_sync"))
            .unwrap_or(false)
    }

    pub(crate) async fn copy_state(&self, set_id: &str, node: &str) -> Option<String> {
        self.sets
            .lock()
            .await
            .get(set_id)
            .and_then(|set| set.copies.get(node).map(|copy| copy.state.clone()))
    }

    /// A catch-up job is on this copy's lane.
    pub async fn is_catching(&self, set_id: &str, node: &str) -> bool {
        self.sets
            .lock()
            .await
            .get(set_id)
            .and_then(|set| set.copies.get(node).map(|copy| copy.catching))
            .unwrap_or(false)
    }

    /// Node ids of this set's copies, from memory.
    pub(crate) async fn copy_nodes(&self, set_id: &str) -> Vec<String> {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.copies.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// A catch-up source: another copy that is not catching and not refused.
    pub(crate) async fn has_catch_up_source(&self, set_id: &str, node: &str) -> bool {
        let sets = self.sets.lock().await;
        let Some(set) = sets.get(set_id) else {
            return false;
        };
        set.copies.iter().any(|(other, copy)| {
            other.as_str() != node && !copy.catching && !refused_or_failed(&copy.state)
        })
    }

    /// `(node, url)` of this set's copies, from memory.
    pub(crate) async fn copy_urls(&self, set_id: &str) -> Vec<(String, String)> {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| {
                set.copies
                    .iter()
                    .map(|(node, copy)| (node.clone(), copy.url.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn force_lagging(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        self.mark_lagging(set_id, node, 0).await
    }

    pub(crate) async fn revive(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        {
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
            let copy = set
                .copies
                .get_mut(node)
                .context("copy is not on this set")?;
            copy.state = "in_sync".to_string();
            copy.behind_since = None;
        }
        store::set_copy_state(self.cluster.pool(), set_id, node, "in_sync").await?;
        Ok(())
    }

    /// After a database is removed. The next entry starts at lsn 1.
    pub(crate) async fn reset_progress(&self, set_id: &str) {
        let mut sets = self.sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            set.head = 0;
            set.head_fence = 0;
            for copy in set.copies.values_mut() {
                copy.applied = 0;
                copy.state = "in_sync".to_string();
                copy.behind_since = None;
            }
        }
    }

    /// Delete applied log entries, and anything past the retain limits.
    /// One range delete per copy that answers. Tests call this directly.
    pub async fn retain(&self, set_id: &str) -> anyhow::Result<()> {
        self.mover.retain(set_id).await
    }

    /// Catch up every copy of `set_id` that is not in sync and has no catch-up
    /// running, and wait for them. An explicit request: the caller knows a
    /// copy may answer again. A copy that still cannot catch up stays `lagging`.
    pub async fn catch_up(&self, set_id: &str) -> anyhow::Result<()> {
        let nodes: Vec<String> = {
            let sets = self.sets.lock().await;
            let set = sets.get(set_id).context("set is not on this writer")?;
            set.copies
                .iter()
                .filter(|(_, copy)| {
                    copy.state != "in_sync" && !refused_or_failed(&copy.state) && !copy.catching
                })
                .map(|(node, _)| node.clone())
                .collect()
        };
        let mut first = None;
        for node in nodes {
            if let Err(err) = self.catch_up_copy(set_id, &node, None).await {
                first.get_or_insert(err);
            }
        }
        match first {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Catch one copy up on its lane and wait. `Ok` when it reached the head
    /// the job was given. If a catch-up is already running, wait for that job.
    /// `from` is the reference a claim fill reads. `None` lets the job pick
    /// its own source, which a later gap does (M2).
    pub(crate) async fn catch_up_copy(
        &self,
        set_id: &str,
        node: &str,
        from: Option<(String, String, i64)>,
    ) -> anyhow::Result<()> {
        match self.mover.start(set_id, node, from).await? {
            Some(done) => done
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("catch-up task ended"))),
            None => {
                while self.is_catching(set_id, node).await {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Ok(())
            }
        }
    }

    /// Queue a catch-up job and return without waiting. The probe uses this so
    /// one long catch-up does not delay the next set. `Ok` when a job is on
    /// the lane or one is already running.
    pub(crate) async fn start_catch_up(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let _ = self.mover.start(set_id, node, None).await?;
        Ok(())
    }

    /// The probe skips this copy until `finish` records a success or the
    /// backoff elapses.
    pub(crate) async fn in_backoff(&self, set_id: &str, node: &str) -> bool {
        let key = (set_id.to_string(), node.to_string());
        match self.mover.backoff.lock().await.get(&key) {
            Some((_, until)) => Instant::now() < *until,
            None => false,
        }
    }

    pub fn fence(&self) -> i64 {
        self.fence
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub fn set_owner(&mut self, owner: Arc<dyn Owner>) {
        self.mover.owner = Some(Arc::clone(&owner));
        self.owner = Some(owner);
    }

    pub(crate) fn set_shard_fix(&self, fix: std::sync::Weak<dyn ShardFix>) {
        *self.mover.fix.lock().unwrap_or_else(|err| err.into_inner()) = Some(fix);
    }

    pub(crate) async fn schema_of(&self, set_id: &str) -> Vec<String> {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.schema.clone())
            .unwrap_or_default()
    }

    pub(crate) async fn head_fence(&self, set_id: &str) -> (i64, i64) {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| (set.head, set.head_fence))
            .unwrap_or((0, 0))
    }

    /// Hold the probe off this copy while a refill empties it.
    pub(crate) async fn set_catching(&self, set_id: &str, node: &str, catching: bool) {
        let mut sets = self.sets.lock().await;
        if let Some(copy) = sets
            .get_mut(set_id)
            .and_then(|set| set.copies.get_mut(node))
        {
            copy.catching = catching;
        }
    }

    /// Lsns retention has deleted on this set (`0` when it has not run).
    pub(crate) async fn trimmed_to(&self, set_id: &str) -> i64 {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.trimmed)
            .unwrap_or(0)
    }

    /// The refilled copy is a live target at `applied`. The stored row is set
    /// by the layout; this only moves the writer's memory forward.
    pub(crate) async fn align_copy(&self, set_id: &str, node: &str, applied: i64, fence: i64) {
        {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                if applied >= set.head {
                    set.head = applied;
                    set.head_fence = fence;
                }
                if let Some(copy) = set.copies.get_mut(node) {
                    copy.applied = applied;
                    copy.state = "in_sync".to_string();
                    copy.catching = false;
                    copy.behind_since = None;
                }
            }
        }
        let _ = store::set_copy_state(self.cluster.pool(), set_id, node, "in_sync").await;
    }

    pub fn has_owner(&self) -> bool {
        self.owner.is_some()
    }

    /// Schema `Layout::open` applies. Catch-up of a copy at 0 runs it before replay.
    pub(crate) async fn set_schema(&self, set_id: &str, schema: Vec<String>) {
        if let Some(set) = self.sets.lock().await.get_mut(set_id) {
            set.schema = schema;
        }
    }

    pub fn stop_renew(&self) {
        if let Some(task) = &self.renew {
            task.abort();
        }
    }

    /// Renew. The fence does not move while this holder keeps the lease.
    pub async fn renew(&self) -> anyhow::Result<Option<i64>> {
        let secs = self.cluster.config().lease.as_secs_f64();
        match store::claim_lease(self.cluster.pool(), &self.lease, &self.holder, secs).await? {
            Some((fence, until)) => {
                *self.lease_until.lock().await = until;
                Ok(Some(fence))
            }
            None => {
                self.stopped.store(true, Ordering::Relaxed);
                Ok(None)
            }
        }
    }

    #[cfg(feature = "fault")]
    pub fn sends(&self) -> u64 {
        self.sends.load(Ordering::Relaxed)
    }

    /// Most entries ever in flight at once to this copy of `set_id`, live and
    /// catch-up sends together.
    #[cfg(feature = "fault")]
    pub async fn peak_in_flight(&self, set_id: &str, node_id: &str) -> u32 {
        self.sets
            .lock()
            .await
            .get(set_id)
            .and_then(|set| set.copies.get(node_id))
            .map(|copy| copy.peak.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    #[cfg(feature = "fault")]
    pub async fn lagged_at(&self, node_id: &str) -> Option<i64> {
        self.lagged_at.lock().await.get(node_id).copied()
    }

    /// `(from, to)` of each `_repl_log` range read the last catch-up job made
    /// for `set_id`. Earlier jobs for that set are dropped.
    #[cfg(feature = "fault")]
    pub async fn catch_up_reads(&self, set_id: &str) -> Vec<(i64, i64)> {
        self.mover
            .reads
            .lock()
            .await
            .get(set_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Catch-up sends refused with an error that is not a guard reply.
    #[cfg(feature = "fault")]
    pub(crate) fn rejected_replays(&self) -> u64 {
        self.mover.rejected.load(Ordering::Relaxed)
    }

    /// Test hook: mark a copy `refused` with no occupied lsn, so later writes skip it.
    #[cfg(feature = "fault")]
    pub async fn force_refused(&self, set_id: &str, node: &str) {
        self.mover.mark_refused(set_id, node).await;
    }

    /// Test hook: drop every copy's lane so the next send gets `lane closed`.
    #[cfg(feature = "fault")]
    pub async fn close_lanes(&self, set_id: &str) {
        let mut sets = self.sets.lock().await;
        let Some(set) = sets.get_mut(set_id) else {
            return;
        };
        for copy in set.copies.values_mut() {
            let (tx, rx) = mpsc::unbounded_channel();
            drop(rx);
            copy.tx = tx;
        }
    }

    /// Test hook: start a new lane task for each copy after `close_lanes`.
    #[cfg(feature = "fault")]
    pub async fn reopen_lanes(&self, set_id: &str) {
        let mut sets = self.sets.lock().await;
        let Some(set) = sets.get_mut(set_id) else {
            return;
        };
        let namespace = set.row.namespace.clone();
        let database = set.row.database.clone();
        for (node, copy) in &mut set.copies {
            let (tx, rx) = mpsc::unbounded_channel();
            spawn_lane(
                self.cluster.clone(),
                namespace.clone(),
                database.clone(),
                node.clone(),
                copy.url.clone(),
                copy_slot(set_id, node),
                rx,
                Arc::clone(&self.sends),
                Arc::new(AtomicU32::new(0)),
                Arc::clone(&copy.peak),
                Arc::clone(&self.mover.applied),
            );
            copy.tx = tx;
        }
    }

    /// Test hook: lsns issued and not yet resolved.
    #[cfg(feature = "fault")]
    pub async fn unsettled_lsns(&self, set_id: &str) -> Vec<i64> {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.unsettled.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Test hook: the in-memory head this writer will issue from.
    #[cfg(feature = "fault")]
    pub async fn writer_head(&self, set_id: &str) -> i64 {
        self.head(set_id).await
    }

    /// Test hook: occupied-gate waits that slept on `Notify` (not 20 ms polls).
    #[cfg(feature = "fault")]
    pub fn occupied_gate_waits(&self) -> u64 {
        self.gate_waits.load(Ordering::Relaxed)
    }

    /// Test hook: set a copy's in-memory `applied` behind what the copy holds.
    #[cfg(feature = "fault")]
    pub async fn stale_applied(&self, set_id: &str, node: &str, applied: i64) {
        if let Some(copy) = self
            .sets
            .lock()
            .await
            .get_mut(set_id)
            .and_then(|set| set.copies.get_mut(node))
        {
            copy.applied = applied;
        }
    }

    /// Test hook: the common point recorded when this copy was quarantined.
    #[cfg(feature = "fault")]
    pub async fn common_point(&self, set_id: &str, node: &str) -> Option<i64> {
        self.sets
            .lock()
            .await
            .get(set_id)
            .and_then(|set| set.copies.get(node).and_then(|copy| copy.common))
    }

    /// Test hook: `settle_short` resends of `Job::Entry` to one copy.
    #[cfg(feature = "fault")]
    pub async fn short_resends(&self, set_id: &str, node: &str) -> u64 {
        self.mover
            .short_resends
            .lock()
            .await
            .get(&copy_slot(set_id, node))
            .copied()
            .unwrap_or(0)
    }

    pub async fn write(&self, set_id: &str, body: Body, tag: &str) -> anyhow::Result<i64> {
        crate::body::accept_sql(&body.sql())?;
        if self.stopped.load(Ordering::Relaxed) {
            anyhow::bail!("writer stopped");
        }
        let now = epoch();
        if now >= *self.lease_until.lock().await {
            anyhow::bail!("lease expired");
        }

        let mut pending = Some(Entry {
            lsn: 0,
            prev: 0,
            prev_fence: 0,
            fence: self.fence,
            tag: tag.to_string(),
            at: iso_now(),
            body,
        });
        // The gate and the issue share one lock: a waiter never sees a free
        // gate then fails because another write occupied it. The lsn is queued
        // on every target lane under that lock, so lanes receive entries in
        // lsn order, and a catch-up job queued under the same lock is either
        // before or after this entry. `Unsettle` is created before any send,
        // so a closed lane cannot leave the lsn in `unsettled`.
        let (entry, waits, lags, ack, unsettle) = loop {
            if self.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            // A shard copy that missed the claim answers here, or the write
            // stays queued. The lsn is not issued while it is still unseen (H5).
            if self.has_unseen(set_id).await {
                self.admit_unseen(set_id).await?;
            }
            // Subscribe before the lock so a `settle` notify cannot be missed
            // between seeing `occupied` and waiting.
            let wait = self.mover.gate.notified();
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
            if !set.unseen.is_empty() {
                drop(sets);
                anyhow::bail!("unseen copy");
            }
            if !set.occupied.is_empty() {
                drop(sets);
                #[cfg(feature = "fault")]
                self.gate_waits.fetch_add(1, Ordering::Relaxed);
                wait.await;
                continue;
            }
            if set.row.lease != self.lease {
                anyhow::bail!("set lease does not match this writer");
            }
            let mut entry = pending.take().expect("issued once");
            let ack = set.row.ack;
            let lsn = set.head + 1;
            let prev = set.head;
            let prev_fence = set.head_fence;
            entry.lsn = lsn;
            entry.prev = prev;
            entry.prev_fence = prev_fence;

            let lag_entries = self.cluster.config().lag_entries;
            let lag_for = self.cluster.config().lag;
            let mut targets = Vec::new();
            let mut lags = Vec::new();
            for (node, copy) in set.copies.iter_mut() {
                if copy.catching {
                    // Behind on purpose: its catch-up is ahead of this entry
                    // on the lane. The lag limit does not apply.
                    targets.push((node.clone(), copy.tx.clone()));
                    continue;
                }
                if copy.state != "in_sync" {
                    continue;
                }
                let behind = lsn.saturating_sub(copy.applied);
                if copy.applied < prev && copy.behind_since.is_none() {
                    copy.behind_since = Some(Instant::now());
                }
                let timed = copy
                    .behind_since
                    .map(|t| t.elapsed() >= lag_for)
                    .unwrap_or(false);
                if behind >= lag_entries as i64 || (behind > 1 && timed) {
                    copy.state = "lagging".to_string();
                    lags.push(node.clone());
                    continue;
                }
                targets.push((node.clone(), copy.tx.clone()));
            }
            if targets.is_empty() {
                drop(sets);
                for node in &lags {
                    let _ = self.mark_lagging(set_id, node, lsn).await;
                }
                anyhow::bail!("no in-sync copy");
            }
            set.head = lsn;
            set.head_fence = self.fence;
            set.unsettled.insert(lsn);
            let unsettle = Unsettle {
                sets: Arc::clone(&self.sets),
                set_id: set_id.to_string(),
                lsn,
            };
            let entry = Arc::new(entry);
            let mut waits = Vec::new();
            for (node, lane) in targets {
                let (reply_tx, reply_rx) = oneshot::channel();
                if lane
                    .send(Job::Entry {
                        entry: Arc::clone(&entry),
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    if set.head == entry.lsn {
                        set.head = entry.prev;
                        set.head_fence = entry.prev_fence;
                    }
                    drop(sets);
                    drop(unsettle);
                    anyhow::bail!("lane closed");
                }
                waits.push((node, reply_rx));
            }
            break (entry, waits, lags, ack, unsettle);
        };
        for node in &lags {
            store::set_copy_state(self.cluster.pool(), set_id, node, "lagging").await?;
            self.lagged_at
                .lock()
                .await
                .entry(node.clone())
                .or_insert(entry.lsn);
        }

        let mut pending = waits.len();
        let mut committed: Vec<String> = Vec::new();
        let mut resend: Vec<String> = Vec::new();
        let mut gaps = 0_usize;
        let mut refusing: Vec<(String, anyhow::Error)> = Vec::new();
        let mut fenced = false;
        // Replies are polled here. One task per copy would only forward the
        // oneshot into a channel; a 200-write burst on two copies spawned 400
        // of those. Leftovers after ack move into `settle_late` as this set.
        let mut replies = FuturesUnordered::new();
        for (node, reply_rx) in waits {
            replies.push(await_reply(node, reply_rx));
        }
        while pending > 0 {
            let Some((node, result)) = replies.next().await else {
                break;
            };
            pending -= 1;
            match classify(&result) {
                Reply::Committed => {
                    let applied = result.as_ref().map(|r| r.applied_lsn).unwrap_or(entry.lsn);
                    self.note_applied(set_id, &node, applied).await;
                    committed.push(node);
                }
                Reply::Fenced => {
                    self.stopped.store(true, Ordering::Relaxed);
                    fenced = true;
                }
                Reply::Resend => {
                    match &result {
                        Ok(_) => {
                            gaps += 1;
                            self.mover.on_gap(set_id, &node, entry.lsn).await
                        }
                        Err(err) => {
                            // A failed Postgres state write must not abandon an issued lsn.
                            if let Err(mark_err) = self.mark_lagging(set_id, &node, entry.lsn).await
                            {
                                eprintln!(
                                    "surrealastic: mark_lagging {set_id} {node} lsn {}: {mark_err:#}",
                                    entry.lsn
                                );
                            }
                            if err.is_transport() {
                                self.cluster.disconnect(&node).await;
                            }
                        }
                    }
                    resend.push(node);
                }
                Reply::Refused(err) => refusing.push((node, err)),
                Reply::Out => {
                    self.mover.note_out(set_id, &node, entry.lsn).await;
                }
            }
            // Ack is met: slower copies may still be writing. Otherwise wait
            // for every copy, in case another one commits this lsn.
            if committed.len() >= ack as usize && !fenced {
                break;
            }
        }
        if fenced {
            if committed.is_empty() {
                self.rollback_head(set_id, entry.as_ref()).await;
            }
            anyhow::bail!("fenced");
        }
        if committed.len() >= ack as usize {
            // Another copy committed: a copy that rejected this body does not
            // hold the state its log claims.
            for (node, _) in refusing {
                self.mover.mark_refused(set_id, &node).await;
                if let Err(err) = self.mover.repair(set_id, &node, &entry).await {
                    eprintln!("surrealastic: repair {set_id} {node}: {err:#}");
                }
            }
            if pending > 0 {
                self.settle_late(set_id, Arc::clone(&entry), replies);
            }
            self.mover.note_written(set_id, entry.lsn).await;
            return Ok(entry.lsn);
        }
        let short_on_gaps = committed.is_empty()
            && refusing.is_empty()
            && !resend.is_empty()
            && gaps == resend.len()
            && self.mover.unsettled_below(set_id, entry.lsn).await;
        if committed.is_empty() && !short_on_gaps {
            // Nobody committed: the entry never became history.
            let every_copy_rejected = !refusing.is_empty() && resend.is_empty();
            let is_tip = self.mover.is_tip(set_id, entry.lsn).await;
            if every_copy_rejected && !is_tip {
                // A newer lsn is already issued (recover.md step 4). Rolling
                // back would leave an lsn with no log row under it: fill it
                // with an empty entry tagged `hole`, then the successors land.
                // The hole task owns occupied and unsettled; this caller gets
                // the rejection without waiting for ack copies to hold it.
                self.mover
                    .queue_hole(set_id, entry.as_ref(), ack as usize, unsettle)
                    .await;
                if let Some((_, err)) = refusing.into_iter().next() {
                    return Err(err);
                }
                anyhow::bail!("acked 0 of {ack}");
            } else if !is_tip {
                // Transport miss, and a newer lsn is already issued: rollback
                // would be a no-op and leave the head past every copy. Rederive
                // from `_repl:state` the way `load_set` does on restart.
                self.mover.rederive_head(set_id).await;
            } else {
                // The head moves back when this lsn is still the tip. A copy
                // that missed it on transport is `lagging` and is caught up
                // later. `lost` is not called.
                self.rollback_head(set_id, entry.as_ref()).await;
            }
            drop(unsettle);
            if let Some((_, err)) = refusing.into_iter().next() {
                return Err(err);
            }
            anyhow::bail!("acked 0 of {ack}");
        }
        // Short of ack. Either a copy committed (the entry is history), or every
        // copy answered `gap` behind an earlier lsn that may become a hole.
        // The lsn stays occupied by this body until `ack` copies hold it. A
        // task owns the outcome, so a caller that stops waiting does not leave
        // the set stuck.
        {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.occupied.insert(entry.lsn);
                // Copies out of the live stream that may still take the entry.
                for (node, copy) in &set.copies {
                    let known = committed.contains(node)
                        || resend.contains(node)
                        || refusing.iter().any(|(n, _)| n == node);
                    if !known && copy.state == "lagging" {
                        resend.push(node.clone());
                    }
                }
            }
        }
        let mover = self.mover.clone();
        let set_id = set_id.to_string();
        let settled = tokio::spawn(async move {
            let result = mover
                .settle_short(&set_id, entry, ack as usize, committed, refusing, resend)
                .await;
            drop(unsettle);
            result
        });
        settled
            .await
            .unwrap_or_else(|err| Err(anyhow::anyhow!("settle task: {err}")))
    }

    async fn rollback_head(&self, set_id: &str, entry: &Entry) {
        let mut sets = self.sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            if set.head == entry.lsn {
                set.head = entry.prev;
                set.head_fence = entry.prev_fence;
            }
        }
    }

    /// A copy's position only moves forward: a reply that arrives after a later
    /// one (or after catch-up passed it) does not take it back.
    async fn note_applied(&self, set_id: &str, node: &str, applied: i64) {
        let mut sets = self.sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            let head = set.head;
            if let Some(copy) = set.copies.get_mut(node) {
                copy.applied = copy.applied.max(applied);
                // 1s behind means a second with no progress, not a second of being one write short.
                copy.behind_since = if copy.applied >= head {
                    None
                } else {
                    Some(Instant::now())
                };
            }
        }
    }

    async fn mark_lagging(&self, set_id: &str, node: &str, lsn: i64) -> anyhow::Result<()> {
        mark_lagging(
            &self.cluster,
            &self.sets,
            &self.lagged_at,
            set_id,
            node,
            lsn,
        )
        .await
    }

    /// The ack returned before every copy answered. A copy that later fails or
    /// times out is missing `lsn`: it goes `lagging` instead of staying in the
    /// live stream. A late `gap` starts its catch-up. One task drains the
    /// replies still outstanding; they are not a task each.
    fn settle_late<F>(&self, set_id: &str, entry: Arc<Entry>, mut replies: FuturesUnordered<F>)
    where
        F: Future<Output = (String, Result<ApplyReply, SendError>)> + Send + 'static,
    {
        let mover = self.mover.clone();
        let set_id = set_id.to_string();
        let lsn = entry.lsn;
        tokio::spawn(async move {
            while let Some((node, result)) = replies.next().await {
                let failed_transport = match &result {
                    Ok(reply) if matches!(reply.status, ApplyStatus::Ok | ApplyStatus::Already) => {
                        let mut sets = mover.sets.lock().await;
                        if let Some(copy) = sets
                            .get_mut(&set_id)
                            .and_then(|set| set.copies.get_mut(&node))
                        {
                            copy.applied = copy.applied.max(reply.applied_lsn);
                        }
                        continue;
                    }
                    Ok(reply) if reply.status == ApplyStatus::Fenced => {
                        mover.stopped.store(true, Ordering::Relaxed);
                        continue;
                    }
                    Ok(reply) if matches!(reply.status, ApplyStatus::Gap { .. }) => {
                        mover.on_gap(&set_id, &node, lsn).await;
                        continue;
                    }
                    Ok(reply) if reply.status == ApplyStatus::Divergent => {
                        // A shard is refilled from the commit set. A plain set's
                        // late `divergent` is not a second snapshot: the live
                        // path already rebuilds a reply that arrives before ack.
                        let shard = mover
                            .sets
                            .lock()
                            .await
                            .get(&set_id)
                            .is_some_and(|set| set.shard);
                        if shard {
                            mover.note_out(&set_id, &node, lsn).await;
                            continue;
                        }
                        false
                    }
                    Ok(_) => false,
                    Err(SendError::Transport(_)) => true,
                    Err(SendError::Resource(_)) => false,
                    // Rejected the body another copy committed.
                    Err(SendError::Body(_)) => {
                        mover.mark_refused(&set_id, &node).await;
                        if let Err(err) = mover.repair(&set_id, &node, &entry).await {
                            eprintln!("surrealastic: repair {set_id} {node}: {err:#}");
                        }
                        continue;
                    }
                };
                // Catch-up may have filled the copy while this reply was in flight.
                let missing = {
                    let sets = mover.sets.lock().await;
                    sets.get(&set_id)
                        .and_then(|set| set.copies.get(&node))
                        .is_some_and(|copy| copy.applied < lsn && !copy.catching)
                };
                if !missing {
                    continue;
                }
                let _ = mark_lagging(
                    &mover.cluster,
                    &mover.sets,
                    &mover.lagged_at,
                    &set_id,
                    &node,
                    lsn,
                )
                .await;
                if failed_transport {
                    mover.cluster.disconnect(&node).await;
                }
            }
        });
    }
}

impl Mover {
    /// A `divergent` reply. A shard is emptied and refilled from the commit
    /// set. Any other copy is snapshotted from the reference. The extra tail
    /// stays off the reference (divergence.md step 3, recover.md step 8).
    async fn note_out(&self, set_id: &str, node: &str, lsn: i64) {
        let shard = self
            .sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| set.shard);
        if shard {
            let _ = lsn;
            if let Err(err) = self.refill_shard(set_id, node).await {
                eprintln!("surrealastic: refill {set_id} {node}: {err:#}");
                fail_at(&self.cluster, &self.sets, set_id, node, None).await;
            }
            return;
        }
        let common = self.common_against(set_id, node).await;
        fail_at(&self.cluster, &self.sets, set_id, node, common).await;
        // The extra tail is still on the copy. The snapshot removes it and
        // catches up from the reference. A plain set does not call the owner.
        if let Err(err) = self.rebuild(set_id, node).await {
            eprintln!("surrealastic: rebuild {set_id} {node}: {err:#}");
        }
    }

    /// Common point of `node` and an in-sync copy, when both logs can be read.
    async fn common_against(&self, set_id: &str, node: &str) -> Option<i64> {
        let (namespace, database, copy_url, reference) = {
            let sets = self.sets.lock().await;
            let set = sets.get(set_id)?;
            let copy = set.copies.get(node)?;
            let reference = set
                .copies
                .iter()
                .find(|(id, other)| id.as_str() != node && other.state == "in_sync")
                .or_else(|| set.copies.iter().find(|(id, _)| id.as_str() != node))?;
            (
                set.row.namespace.clone(),
                set.row.database.clone(),
                copy.url.clone(),
                (reference.0.clone(), reference.1.url.clone()),
            )
        };
        let copy = self.cluster.conn(node, &copy_url).await.ok()?;
        let source = self.cluster.conn(&reference.0, &reference.1).await.ok()?;
        let (copy_at, _) = crate::link::state_of(&copy, &namespace, &database)
            .await
            .ok()?;
        let (source_at, _) = crate::link::state_of(&source, &namespace, &database)
            .await
            .ok()?;
        let tip = copy_at.min(source_at);
        if tip == 0 {
            return Some(0);
        }
        let left = crate::link::log_fences(&source, &namespace, &database, 1, tip)
            .await
            .ok()?;
        let right = crate::link::log_fences(&copy, &namespace, &database, 1, tip)
            .await
            .ok()?;
        Some(common_point(&left, &right, tip))
    }

    /// This copy rejected a body another copy committed (recover.md step 3).
    /// It gets no entries, no catch-up, and no reads until it is repaired.
    async fn mark_refused(&self, set_id: &str, node: &str) {
        {
            let mut sets = self.sets.lock().await;
            if let Some(copy) = sets
                .get_mut(set_id)
                .and_then(|set| set.copies.get_mut(node))
            {
                copy.state = "refused".to_string();
                copy.catching = false;
                copy.behind_since = None;
            }
        }
        let _ = store::set_copy_state(self.cluster.pool(), set_id, node, "refused").await;
    }

    fn shard_fix(&self) -> Option<Arc<dyn ShardFix>> {
        self.fix
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            .and_then(|fix| fix.upgrade())
    }

    /// Empty this shard copy and refill it from the commit set. With no layout
    /// hook the copy is `failed` and is not caught up from its other copy.
    async fn refill_shard(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let Some(fix) = self.shard_fix() else {
            fail_at(&self.cluster, &self.sets, set_id, node, None).await;
            return Ok(());
        };
        fix.refill_copy(set_id, node).await
    }

    async fn replay_tail(&self, set_id: &str) -> anyhow::Result<()> {
        let Some(fix) = self.shard_fix() else {
            return Ok(());
        };
        fix.replay_after_cursor(set_id).await
    }

    async fn current_head(&self, set_id: &str) -> i64 {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.head)
            .unwrap_or(0)
    }

    /// Head becomes the highest tip among copies that answer. Their stored
    /// `applied_lsn` is not written. Copies that do not answer are not sources.
    async fn rederive_reachable(&self, set_id: &str) {
        let (namespace, database, copies) = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return;
            };
            (
                set.row.namespace.clone(),
                set.row.database.clone(),
                set.copies
                    .iter()
                    .map(|(node, copy)| (node.clone(), copy.url.clone()))
                    .collect::<Vec<_>>(),
            )
        };
        let mut reached = Vec::new();
        let mut silent = Vec::new();
        for (node, url) in copies {
            let Ok(conn) = self.cluster.conn(&node, &url).await else {
                silent.push(node);
                continue;
            };
            let Ok((applied, applied_fence)) =
                crate::link::state_of(&conn, &namespace, &database).await
            else {
                silent.push(node);
                continue;
            };
            reached.push((node, applied, applied_fence));
        }
        if reached.is_empty() {
            return;
        }
        let (head, head_fence) = reached
            .iter()
            .map(|(_, applied, fence)| (*applied, *fence))
            .max()
            .unwrap();
        let mut at_head = Vec::new();
        {
            let mut sets = self.sets.lock().await;
            let Some(set) = sets.get_mut(set_id) else {
                return;
            };
            set.head = head;
            set.head_fence = head_fence;
            for (node, applied, _) in &reached {
                if let Some(copy) = set.copies.get_mut(node) {
                    copy.applied = *applied;
                    if *applied >= head && !refused_or_failed(&copy.state) {
                        at_head.push(node.clone());
                    }
                }
            }
        }
        for node in at_head {
            let applied = reached
                .iter()
                .find(|(id, _, _)| id == &node)
                .map(|(_, applied, _)| *applied)
                .unwrap_or(head);
            self.mark_in_sync(set_id, &node, applied).await;
        }
        for node in silent {
            let _ = mark_lagging(
                &self.cluster,
                &self.sets,
                &self.lagged_at,
                set_id,
                &node,
                head,
            )
            .await;
        }
    }

    /// Repair a `refused` copy, cheapest check first (divergence.md step 5).
    /// A shard's data step refills from the commit set. `lost` is not called.
    async fn repair(&self, set_id: &str, node: &str, entry: &Arc<Entry>) -> anyhow::Result<()> {
        let (namespace, database, copies, shard) = {
            let sets = self.sets.lock().await;
            let set = sets.get(set_id).context("set is not on this writer")?;
            let shard = set.shard;
            let copies: Vec<(String, String)> = set
                .copies
                .iter()
                .map(|(id, copy)| (id.clone(), copy.url.clone()))
                .collect();
            (
                set.row.namespace.clone(),
                set.row.database.clone(),
                copies,
                shard,
            )
        };
        let Some((source, source_url)) = copies
            .iter()
            .find(|(id, _)| id != node)
            .map(|(id, url)| (id.clone(), url.clone()))
        else {
            anyhow::bail!("no copy that committed to compare {node} with");
        };
        let refused_url = copies
            .iter()
            .find(|(id, _)| id == node)
            .map(|(_, url)| url.clone())
            .context("refused copy")?;
        let committed_version = self.version_of(set_id, &source, &source_url).await?;
        let refused_version = self.version_of(set_id, node, &refused_url).await?;
        if committed_version != refused_version {
            fail_at(&self.cluster, &self.sets, set_id, node, None).await;
            return Ok(());
        }
        let before = self
            .schema_info(&refused_url, node, &namespace, &database)
            .await?;
        self.ensure_copies(set_id, &namespace, &database, &copies)
            .await?;
        let after = self
            .schema_info(&refused_url, node, &namespace, &database)
            .await?;
        if before != after {
            // `ensure` changed this copy. One resend, then catch-up. No snapshot.
            return self.resend_once(set_id, node, entry).await;
        }
        if shard {
            // Rows differ. Empty this copy and refill it from the commit set.
            // The other copy's log is not the source, and its lsn is not moved.
            return self.refill_shard(set_id, node).await;
        }
        // Rows differ. Snapshot from a copy that committed, then send the same
        // entry once. A second refusal is the node: `failed`, and no further send.
        self.rebuild(set_id, node).await?;
        match self.send_entry(set_id, node, entry).await {
            Ok(reply) if matches!(reply.status, ApplyStatus::Ok | ApplyStatus::Already) => {
                self.mark_repaired(set_id, node, reply.applied_lsn.max(entry.lsn))
                    .await;
                Ok(())
            }
            Ok(_) | Err(SendError::Body(_)) => {
                fail_at(&self.cluster, &self.sets, set_id, node, None).await;
                Ok(())
            }
            Err(err) => Err(anyhow::anyhow!("{err:#}")),
        }
    }

    /// The one resend after `ensure` changed the refused copy.
    async fn resend_once(
        &self,
        set_id: &str,
        node: &str,
        entry: &Arc<Entry>,
    ) -> anyhow::Result<()> {
        match self.send_entry(set_id, node, entry).await {
            Ok(reply) if matches!(reply.status, ApplyStatus::Ok | ApplyStatus::Already) => {
                self.mark_repaired(set_id, node, reply.applied_lsn.max(entry.lsn))
                    .await;
                let head = self
                    .sets
                    .lock()
                    .await
                    .get(set_id)
                    .map(|set| set.head)
                    .unwrap_or(entry.lsn);
                if reply.applied_lsn < head {
                    let _ = self.start(set_id, node, None).await;
                }
                Ok(())
            }
            Ok(_) | Err(SendError::Body(_)) => Ok(()),
            Err(err) => Err(anyhow::anyhow!("{err:#}")),
        }
    }

    async fn send_entry(
        &self,
        set_id: &str,
        node: &str,
        entry: &Arc<Entry>,
    ) -> Result<ApplyReply, SendError> {
        let tx = {
            let sets = self.sets.lock().await;
            sets.get(set_id)
                .and_then(|set| set.copies.get(node))
                .map(|copy| copy.tx.clone())
                .ok_or_else(|| SendError::Transport(anyhow::anyhow!("lane closed")))?
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(Job::Entry {
            entry: Arc::clone(entry),
            reply: reply_tx,
        })
        .map_err(|_| SendError::Transport(anyhow::anyhow!("lane closed")))?;
        reply_rx
            .await
            .unwrap_or_else(|_| Err(SendError::Transport(anyhow::anyhow!("lane closed"))))
    }

    /// A refused repair reached `applied`. The copy is a live target again.
    async fn mark_repaired(&self, set_id: &str, node: &str, applied: i64) {
        {
            let mut sets = self.sets.lock().await;
            if let Some(copy) = sets
                .get_mut(set_id)
                .and_then(|set| set.copies.get_mut(node))
            {
                copy.state = "in_sync".to_string();
                copy.applied = copy.applied.max(applied);
                copy.catching = false;
                copy.behind_since = None;
            }
        }
        let _ = store::set_copy_state(self.cluster.pool(), set_id, node, "in_sync").await;
    }

    async fn version_of(&self, set_id: &str, node: &str, url: &str) -> anyhow::Result<String> {
        #[cfg(feature = "fault")]
        if let Some(version) = self.cluster.substituted_version(set_id, node) {
            return Ok(version);
        }
        #[cfg(not(feature = "fault"))]
        let _ = (set_id, node);
        crate::http::version(self.cluster.config(), url).await
    }

    /// `INFO FOR DB` plus each table it names. Field definitions live on
    /// `INFO FOR TABLE`, so a field `OVERWRITE` shows up here.
    async fn schema_info(
        &self,
        url: &str,
        node: &str,
        namespace: &str,
        database: &str,
    ) -> anyhow::Result<String> {
        let conn = self.cluster.conn(node, url).await?;
        let db = crate::link::query_json(&conn, namespace, database, "INFO FOR DB;")
            .await
            .context("info for db")?;
        let mut tables = db
            .get("tables")
            .and_then(|value| value.as_object())
            .map(|map| map.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        tables.sort();
        let mut text = normalize_info(&db);
        for table in tables {
            let quoted = crate::guard::quote_ident(&table);
            let info = crate::link::query_json(
                &conn,
                namespace,
                database,
                &format!("INFO FOR TABLE {quoted};"),
            )
            .await
            .with_context(|| format!("info for table {table}"))?;
            text.push('\n');
            text.push_str(&normalize_info(&info));
        }
        Ok(text)
    }

    async fn ensure_copies(
        &self,
        set_id: &str,
        namespace: &str,
        database: &str,
        copies: &[(String, String)],
    ) -> anyhow::Result<()> {
        let mut statements = {
            let sets = self.sets.lock().await;
            sets.get(set_id)
                .map(|set| set.schema.clone())
                .unwrap_or_default()
        };
        if let Some(owner) = &self.owner {
            statements.extend(owner.schema(set_id).await?);
        }
        let extra = crate::layout::join_schema(&statements);
        for (node, url) in copies {
            let conn = self.cluster.conn(node, url).await?;
            crate::link::ensure(&conn, namespace, database).await?;
            if !extra.trim().is_empty() {
                crate::link::raw(&conn, namespace, database, &extra)
                    .await
                    .context("repair schema")?;
            }
        }
        Ok(())
    }

    async fn mark_in_sync(&self, set_id: &str, node: &str, applied: i64) {
        let write_sync = {
            let mut sets = self.sets.lock().await;
            if let Some(copy) = sets
                .get_mut(set_id)
                .and_then(|set| set.copies.get_mut(node))
            {
                copy.applied = copy.applied.max(applied);
                if refused_or_failed(&copy.state) {
                    false
                } else {
                    if !copy.catching {
                        copy.state = "in_sync".to_string();
                    }
                    copy.behind_since = None;
                    true
                }
            } else {
                false
            }
        };
        if write_sync {
            let _ = store::set_copy_state(self.cluster.pool(), set_id, node, "in_sync").await;
        }
    }

    async fn settle(&self, set_id: &str, lsn: i64) {
        {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.occupied.remove(&lsn);
            }
        }
        self.gate.notify_waiters();
    }

    /// A catch-up job is on this copy's lane.
    async fn copy_catching(&self, set_id: &str, node: &str) -> bool {
        self.sets
            .lock()
            .await
            .get(set_id)
            .and_then(|set| set.copies.get(node).map(|copy| copy.catching))
            .unwrap_or(false)
    }

    #[cfg(feature = "fault")]
    async fn count_short_resend(&self, set_id: &str, node: &str) {
        *self
            .short_resends
            .lock()
            .await
            .entry(copy_slot(set_id, node))
            .or_insert(0) += 1;
    }

    /// An lsn below `lsn` is issued and not yet resolved.
    async fn unsettled_below(&self, set_id: &str, lsn: i64) -> bool {
        let sets = self.sets.lock().await;
        sets.get(set_id)
            .is_some_and(|set| set.unsettled.range(..lsn).next().is_some())
    }

    async fn is_tip(&self, set_id: &str, lsn: i64) -> bool {
        let sets = self.sets.lock().await;
        sets.get(set_id).is_some_and(|set| set.head == lsn)
    }

    /// Read `_repl:state` from every reachable copy and set the head to the
    /// highest `(applied_lsn, applied_fence)`, the same rule as `load_set`. A
    /// copy at that head is `in_sync`; a copy behind it is caught up.
    async fn rederive_head(&self, set_id: &str) {
        let (namespace, database, copies) = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return;
            };
            (
                set.row.namespace.clone(),
                set.row.database.clone(),
                set.copies
                    .iter()
                    .map(|(node, copy)| (node.clone(), copy.url.clone()))
                    .collect::<Vec<_>>(),
            )
        };
        let mut reached = Vec::new();
        for (node, url) in copies {
            let Ok(conn) = self.cluster.conn(&node, &url).await else {
                continue;
            };
            let Ok((applied, applied_fence)) =
                crate::link::state_of(&conn, &namespace, &database).await
            else {
                continue;
            };
            reached.push((node, applied, applied_fence));
        }
        if reached.is_empty() {
            return;
        }
        let (head, head_fence) = reached
            .iter()
            .map(|(_, applied, fence)| (*applied, *fence))
            .max()
            .unwrap();
        let mut behind = Vec::new();
        let mut at_head = Vec::new();
        {
            let mut sets = self.sets.lock().await;
            let Some(set) = sets.get_mut(set_id) else {
                return;
            };
            set.head = head;
            set.head_fence = head_fence;
            for (node, applied, _) in &reached {
                if let Some(copy) = set.copies.get_mut(node) {
                    copy.applied = *applied;
                }
            }
            for (node, copy) in &set.copies {
                if refused_or_failed(&copy.state) || copy.catching {
                    continue;
                }
                if copy.applied < head {
                    behind.push(node.clone());
                } else if reached.iter().any(|(n, _, _)| n == node) {
                    at_head.push((node.clone(), copy.applied));
                }
            }
        }
        for (node, applied) in at_head {
            self.mark_in_sync(set_id, &node, applied).await;
        }
        for node in behind {
            let _ = self.start(set_id, &node, None).await;
        }
    }

    /// Every copy rejected `entry` and a newer lsn is already issued (recover.md
    /// step 4). Queue an empty entry tagged `hole` at the same lsn, with the
    /// same `prev`, then return. A background task lands it on `ack` copies so
    /// the successors already on the lanes can apply after it. The rejected
    /// body is not used. `unsettle` stays held until the hole settles, so a
    /// successor that answers `gap` waits instead of giving up.
    async fn queue_hole(&self, set_id: &str, entry: &Entry, ack: usize, unsettle: Unsettle) {
        {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.occupied.insert(entry.lsn);
            }
        }
        let hole = Arc::new(Entry {
            lsn: entry.lsn,
            prev: entry.prev,
            prev_fence: entry.prev_fence,
            fence: self.fence,
            tag: HOLE_TAG.to_string(),
            at: iso_now(),
            body: Body::new(),
        });
        let mover = self.clone();
        let set_id = set_id.to_string();
        tokio::spawn(async move {
            mover.land_hole(&set_id, hole, ack).await;
            drop(unsettle);
        });
    }

    /// Send the hole to every copy that may still take it, all at once, and
    /// resend each probe interval until `ack` copies hold it. When the copies
    /// left cannot reach `ack`, wait for a repair the way an occupied lsn does.
    async fn land_hole(&self, set_id: &str, hole: Arc<Entry>, ack: usize) {
        let pause = self.cluster.config().probe;
        let lsn = hole.lsn;
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                self.settle(set_id, lsn).await;
                return;
            }
            let holding = self.holding(set_id, lsn).await;
            if holding.len() >= ack {
                self.settle(set_id, lsn).await;
                return;
            }
            let lanes: Vec<(String, mpsc::UnboundedSender<Job>)> = {
                let sets = self.sets.lock().await;
                sets.get(set_id)
                    .map(|set| {
                        set.copies
                            .iter()
                            .filter(|(node, copy)| {
                                !refused_or_failed(&copy.state) && !holding.contains(node)
                            })
                            .map(|(node, copy)| (node.clone(), copy.tx.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let (tx, mut rx) = mpsc::channel(lanes.len().max(1));
            for (node, lane) in lanes {
                let (reply_tx, reply_rx) = oneshot::channel();
                if lane
                    .send(Job::Entry {
                        entry: Arc::clone(&hole),
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    continue;
                }
                let tx = tx.clone();
                tokio::spawn(async move {
                    let result = reply_rx.await.unwrap_or_else(|_| {
                        Err(SendError::Transport(anyhow::anyhow!("lane closed")))
                    });
                    let _ = tx.send((node, result)).await;
                });
            }
            drop(tx);
            while let Some((node, result)) = rx.recv().await {
                if matches!(classify(&result), Reply::Committed) {
                    self.mark_in_sync(set_id, &node, lsn).await;
                }
            }
            if self.holding(set_id, lsn).await.len() >= ack {
                self.settle(set_id, lsn).await;
                return;
            }
            tokio::time::sleep(pause).await;
        }
    }

    /// Copies that hold `lsn`: in sync and at or past it.
    async fn holding(&self, set_id: &str, lsn: i64) -> Vec<String> {
        let sets = self.sets.lock().await;
        sets.get(set_id)
            .map(|set| {
                set.copies
                    .iter()
                    .filter(|(_, copy)| copy.state == "in_sync" && copy.applied >= lsn)
                    .map(|(node, _)| node.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The entry committed on fewer than `ack` copies. Resend the same entry
    /// to every copy that may still take it, all at once. The first round is
    /// sent immediately; later rounds wait 50 ms, then double up to the probe
    /// interval. Return `Ok(lsn)` once `ack` copies hold it. When some copy
    /// committed, a copy that rejected the body is `refused` and the committed
    /// copies are kept. When the copies left cannot reach `ack`, wait for a
    /// repaired copy. When every copy rejected it, the head rolls back and the
    /// error returns.
    async fn settle_short(
        &self,
        set_id: &str,
        entry: Arc<Entry>,
        ack: usize,
        mut committed: Vec<String>,
        mut refusing: Vec<(String, anyhow::Error)>,
        mut pending: Vec<String>,
    ) -> anyhow::Result<i64> {
        let lsn = entry.lsn;
        let cap = self.cluster.config().probe;
        let mut retry = FIRST_RESEND.min(cap);
        let mut first_round = true;
        let mut catching: Vec<String> = Vec::new();
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                self.settle(set_id, lsn).await;
                anyhow::bail!("writer stopped with lsn {lsn} short of ack");
            }
            // A copy brought to `lsn` by catch-up meanwhile holds it.
            for node in self.holding(set_id, lsn).await {
                if !committed.contains(&node) {
                    committed.push(node.clone());
                }
            }
            pending.retain(|n| !committed.contains(n));
            catching.retain(|n| !committed.contains(n));
            // Catch-up is already on the lane (from `on_gap` or a gap this
            // loop started): do not queue this entry behind it. A finished
            // catch-up that did not reach `lsn` goes back to pending.
            {
                let mut next_catching = Vec::new();
                let mut next_pending = Vec::new();
                for node in catching.drain(..).chain(pending.drain(..)) {
                    if self.copy_catching(set_id, &node).await {
                        if !next_catching.contains(&node) {
                            next_catching.push(node);
                        }
                    } else if !next_pending.contains(&node) {
                        next_pending.push(node);
                    }
                }
                catching = next_catching;
                pending = next_pending;
            }
            if !committed.is_empty() {
                let nodes: Vec<String> = refusing.drain(..).map(|(node, _)| node).collect();
                for node in nodes {
                    self.mark_refused(set_id, &node).await;
                    if let Err(err) = self.repair(set_id, &node, &entry).await {
                        eprintln!("surrealastic: repair {set_id} {node}: {err:#}");
                    }
                }
            }
            if committed.len() >= ack {
                self.settle(set_id, lsn).await;
                self.note_written(set_id, lsn).await;
                return Ok(lsn);
            }
            if pending.is_empty() {
                if committed.is_empty() {
                    if catching.is_empty() {
                        // Every copy rejected the body: it is bad. It never
                        // became history, so `lost` is not called.
                        {
                            let mut sets = self.sets.lock().await;
                            if let Some(set) = sets.get_mut(set_id) {
                                if set.head == lsn {
                                    set.head = entry.prev;
                                    set.head_fence = entry.prev_fence;
                                }
                                set.occupied.remove(&lsn);
                            }
                        }
                        self.gate.notify_waiters();
                        return Err(refusing
                            .into_iter()
                            .next()
                            .map(|(_, err)| err)
                            .unwrap_or_else(|| anyhow::anyhow!("no copy took lsn {lsn}")));
                    }
                    // Catch-up cannot invent an lsn no copy committed. Same
                    // as every copy answering `gap` with nothing under it.
                    self.settle(set_id, lsn).await;
                    self.rederive_head(set_id).await;
                    anyhow::bail!("lsn {lsn} is behind a gap no earlier write fills");
                }
                // Not enough copies left to ack. A repaired copy (step 7)
                // that reaches `lsn`, or a catch-up that `finish`es at it,
                // settles it.
                tokio::time::sleep(retry).await;
                retry = grow_resend_wait(retry, cap);
                continue;
            }
            if !first_round {
                tokio::time::sleep(retry).await;
                retry = grow_resend_wait(retry, cap);
            }
            first_round = false;
            let mut still = Vec::new();
            let mut round_gaps = 0_usize;
            let round = pending.len();
            let mut replies = JoinSet::new();
            for node in pending.drain(..) {
                let lane = {
                    let sets = self.sets.lock().await;
                    sets.get(set_id)
                        .and_then(|set| set.copies.get(&node))
                        .filter(|copy| !refused_or_failed(&copy.state))
                        .map(|copy| copy.tx.clone())
                };
                let Some(lane) = lane else {
                    continue;
                };
                let (reply_tx, reply_rx) = oneshot::channel();
                if lane
                    .send(Job::Entry {
                        entry: Arc::clone(&entry),
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    continue;
                }
                #[cfg(feature = "fault")]
                self.count_short_resend(set_id, &node).await;
                replies.spawn(async move {
                    let result = reply_rx.await.unwrap_or_else(|_| {
                        Err(SendError::Transport(anyhow::anyhow!("lane closed")))
                    });
                    (node, result)
                });
            }
            while let Some(joined) = replies.join_next().await {
                let Ok((node, result)) = joined else {
                    continue;
                };
                match classify(&result) {
                    Reply::Committed => {
                        self.mark_in_sync(set_id, &node, lsn).await;
                        committed.push(node);
                        if committed.len() >= ack {
                            self.settle(set_id, lsn).await;
                            self.note_written(set_id, lsn).await;
                            return Ok(lsn);
                        }
                    }
                    Reply::Resend => {
                        if result.is_ok() {
                            // Behind `prev`. While an earlier lsn is unsettled
                            // its write fills the gap (a commit or a hole);
                            // otherwise catch the copy up from one that holds
                            // the entries. Do not resend behind that job.
                            round_gaps += 1;
                            if !self.unsettled_below(set_id, lsn).await {
                                match self.start(set_id, &node, None).await {
                                    Ok(_) => catching.push(node),
                                    Err(_) => still.push(node),
                                }
                            } else {
                                still.push(node);
                            }
                        } else if result.as_ref().err().is_some_and(SendError::is_transport) {
                            self.cluster.disconnect(&node).await;
                            still.push(node);
                        } else {
                            still.push(node);
                        }
                    }
                    Reply::Refused(err) => refusing.push((node, err)),
                    Reply::Out => {
                        self.note_out(set_id, &node, lsn).await;
                    }
                    Reply::Fenced => {
                        self.stopped.store(true, Ordering::Relaxed);
                        self.settle(set_id, lsn).await;
                        anyhow::bail!("fenced");
                    }
                }
            }
            // Every copy is still behind, nothing committed, and no earlier
            // write is left to fill the gap: this entry cannot land. Catch-up
            // started this round cannot invent the row.
            if committed.is_empty()
                && round > 0
                && round_gaps == round
                && !self.unsettled_below(set_id, lsn).await
            {
                self.settle(set_id, lsn).await;
                self.rederive_head(set_id).await;
                anyhow::bail!("lsn {lsn} is behind a gap no earlier write fills");
            }
            pending = still;
        }
    }

    /// A copy answered `gap`: it is behind. When it was in the live stream, its
    /// catch-up starts now on its lane. The write path does not wait for it and
    /// does not dial: the lane runs the job.
    async fn on_gap(&self, set_id: &str, node: &str, lsn: i64) {
        let start = {
            let sets = self.sets.lock().await;
            // An earlier lsn is still unsettled: no copy may have it yet, and
            // its write fills it (a commit or a hole). Catch-up would find
            // nothing to read.
            sets.get(set_id).is_some_and(|set| {
                set.unsettled.range(..lsn).next().is_none()
                    && set
                        .copies
                        .get(node)
                        .is_some_and(|copy| copy.state == "in_sync" && !copy.catching)
            })
        };
        if start {
            if self.start(set_id, node, None).await.is_err() {
                let _ = mark_lagging(
                    &self.cluster,
                    &self.sets,
                    &self.lagged_at,
                    set_id,
                    node,
                    lsn,
                )
                .await;
            }
        }
    }

    /// Queue a catch-up job on the copy's lane, up to the head as it is now.
    /// Later entries are issued with this copy as a target and queue behind
    /// the job. `None` when a catch-up is already running for the copy.
    async fn start(
        &self,
        set_id: &str,
        node: &str,
        from: Option<(String, String, i64)>,
    ) -> anyhow::Result<Option<oneshot::Receiver<anyhow::Result<()>>>> {
        if self.stopped.load(Ordering::Relaxed) {
            anyhow::bail!("writer stopped");
        }
        let (lane_tx, lane_rx) = oneshot::channel();
        let (to, write_lagging) = {
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
            if set.unseen.contains(node) {
                anyhow::bail!("unseen copy");
            }
            let to = set.head;
            // A claim fill names the reference, including one Postgres still
            // calls `lagging`: that log is the history just chosen (M2). A
            // later gap has no chosen reference. Then in-sync first, then the
            // most advanced other copy. A source short of `to` makes the job
            // wait for it, then fail. A refused or failed copy's rows do not
            // match its log, so the open choice cannot use it.
            let source = match from {
                Some(pinned) if pinned.0 != node => Some(pinned),
                _ => set
                    .copies
                    .iter()
                    .filter(|(other, copy)| {
                        other.as_str() != node && !copy.catching && !refused_or_failed(&copy.state)
                    })
                    .max_by_key(|(_, copy)| (copy.state == "in_sync", copy.applied))
                    .map(|(other, copy)| (other.clone(), copy.url.clone(), copy.applied)),
            };
            let schema = set.schema.clone();
            let commit = set.commit;
            let shard = set.shard;
            let copy = set
                .copies
                .get_mut(node)
                .context("copy is not on this set")?;
            if copy.catching {
                return Ok(None);
            }
            if refused_or_failed(&copy.state) {
                anyhow::bail!(
                    "copy {node} of {set_id} is {}; it is repaired, not caught up",
                    copy.state
                );
            }
            let common = copy.common;
            // `repl_copy` is written only when a copy changes state. The probe
            // starts catch-up on a copy already `lagging`; a `gap` from
            // `in_sync` is the write that needs Postgres.
            let write_lagging = copy.state == "in_sync";
            copy.catching = true;
            if write_lagging {
                copy.state = "lagging".to_string();
            }
            copy.behind_since = None;
            copy.tx
                .send(Job::CatchUp(CatchUp {
                    set_id: set_id.to_string(),
                    to,
                    source,
                    writer_fence: self.fence,
                    rebuild: false,
                    shard,
                    commit,
                    common,
                    owner: self.owner.clone(),
                    schema,
                    #[cfg(feature = "fault")]
                    reads: Arc::clone(&self.reads),
                    rejected: Arc::clone(&self.rejected),
                    stopped: Arc::clone(&self.stopped),
                    reply: lane_tx,
                }))
                .map_err(|_| anyhow::anyhow!("lane closed"))?;
            (to, write_lagging)
        };
        if write_lagging {
            let _ = store::set_copy_state(self.cluster.pool(), set_id, node, "lagging").await;
        }
        let (done_tx, done_rx) = oneshot::channel();
        let mover = self.clone();
        let set_id = set_id.to_string();
        let node = node.to_string();
        tokio::spawn(async move {
            let result = lane_rx
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("lane closed")));
            // The copy that acked is gone. Do not invent its log row and do
            // not write `applied_lsn` backwards: rederive from the copies that
            // answer, then apply the commit set after this shard's cursor.
            let (to, result) = if no_catch_up_source(&result) {
                mover.rederive_reachable(&set_id).await;
                if let Err(err) = mover.replay_tail(&set_id).await {
                    eprintln!("surrealastic: replay {set_id}: {err:#}");
                }
                let head = mover.current_head(&set_id).await;
                (head, Ok(head))
            } else {
                (to, result)
            };
            let out = mover.finish(&set_id, &node, to, result).await;
            let _ = done_tx.send(out);
        });
        Ok(Some(done_rx))
    }

    /// Snapshot `node` from an in-sync copy, then catch up from that `L0`.
    /// The copy may be `failed`. A shard is left for step 8. The caller waits,
    /// so the extra tail is gone before the next use of the copy.
    async fn rebuild(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        if self.stopped.load(Ordering::Relaxed) {
            anyhow::bail!("writer stopped");
        }
        let (lane_tx, lane_rx) = oneshot::channel();
        let to = {
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
            if set.shard {
                return Ok(());
            }
            let to = set.head;
            let source = set
                .copies
                .iter()
                .filter(|(other, copy)| {
                    other.as_str() != node && !copy.catching && !refused_or_failed(&copy.state)
                })
                .max_by_key(|(_, copy)| (copy.state == "in_sync", copy.applied))
                .map(|(other, copy)| (other.clone(), copy.url.clone(), copy.applied));
            let Some(source) = source else {
                anyhow::bail!("no reference to rebuild {node} of {set_id} from");
            };
            let schema = set.schema.clone();
            let commit = set.commit;
            let shard = set.shard;
            let copy = set
                .copies
                .get_mut(node)
                .context("copy is not on this set")?;
            if copy.catching {
                return Ok(());
            }
            let common = copy.common;
            copy.catching = true;
            copy.behind_since = None;
            copy.tx
                .send(Job::CatchUp(CatchUp {
                    set_id: set_id.to_string(),
                    to,
                    source: Some(source),
                    writer_fence: self.fence,
                    rebuild: true,
                    shard,
                    commit,
                    common,
                    owner: self.owner.clone(),
                    schema,
                    #[cfg(feature = "fault")]
                    reads: Arc::clone(&self.reads),
                    rejected: Arc::clone(&self.rejected),
                    stopped: Arc::clone(&self.stopped),
                    reply: lane_tx,
                }))
                .map_err(|_| anyhow::anyhow!("lane closed"))?;
            to
        };
        let result = lane_rx
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("lane closed")));
        self.finish(set_id, node, to, result).await
    }

    /// Every `REPL_CATCHUP_BATCH` committed entries, when the schedule is on.
    async fn note_written(&self, set_id: &str, lsn: i64) {
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        if lsn > 0 && lsn % batch == 0 {
            self.retain_scheduled(set_id).await;
        }
    }

    async fn retain_scheduled(&self, set_id: &str) {
        if !self.cluster.config().retain_log {
            return;
        }
        if let Err(err) = self.retain(set_id).await {
            eprintln!("surrealastic: retain {set_id}: {err:#}");
        }
    }

    /// Delete `_repl_log` through the lsn every copy has applied, and through
    /// anything past `REPL_LOG_RETAIN` or `REPL_LOG_RETAIN_SECS`. One range
    /// delete per copy that answers. A graph commit set is left in place
    /// until `trim_graph` (step 14 archives first).
    pub async fn retain(&self, set_id: &str) -> anyhow::Result<()> {
        let plan = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return Ok(());
            };
            if set.commit && set.row.pool == "graph" && !self.cluster.config().trim_graph {
                return Ok(());
            }
            if set.copies.is_empty() || set.head <= 0 {
                return Ok(());
            }
            let floor = set
                .copies
                .values()
                .map(|copy| copy.applied)
                .min()
                .unwrap_or(0);
            TrimPlan {
                namespace: set.row.namespace.clone(),
                database: set.row.database.clone(),
                commit: set.commit,
                head: set.head,
                trimmed: set.trimmed,
                floor,
                copies: set
                    .copies
                    .iter()
                    .map(|(node, copy)| (node.clone(), copy.url.clone()))
                    .collect(),
            }
        };
        let keep = i64::try_from(self.cluster.config().log_retain_entries).unwrap_or(i64::MAX);
        let mut cap = 0_i64;
        if keep == 0 {
            cap = plan.head;
        } else if plan.head > keep {
            cap = plan.head - keep;
        }
        let aged = self.aged_through(&plan).await;
        let through = plan.floor.max(cap).max(aged).min(plan.head);
        if through <= 0 || through <= plan.trimmed {
            return Ok(());
        }
        let sql = if plan.commit {
            format!("DELETE _repl_log:..={through}; DELETE _layout_commit:..={through};")
        } else {
            format!("DELETE _repl_log:..={through};")
        };
        let mut deleted = 0_u32;
        for (node, url) in &plan.copies {
            let Ok(Ok(conn)) =
                tokio::time::timeout(crate::layout::PROBE_DIAL, self.cluster.conn(node, url)).await
            else {
                continue;
            };
            let deleted_ok = tokio::time::timeout(
                crate::layout::PROBE_DIAL,
                crate::link::raw(&conn, &plan.namespace, &plan.database, &sql),
            )
            .await;
            if matches!(deleted_ok, Ok(Ok(_))) {
                self.cluster.note_trim();
                deleted += 1;
            }
        }
        if deleted > 0 {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.trimmed = set.trimmed.max(through);
            }
        }
        Ok(())
    }

    /// Highest lsn whose `at` is older than `REPL_LOG_RETAIN_SECS`. `0` when
    /// nothing is that old, or the read does not answer.
    async fn aged_through(&self, plan: &TrimPlan) -> i64 {
        let secs = i64::try_from(self.cluster.config().log_retain.as_secs()).unwrap_or(i64::MAX);
        if secs <= 0 {
            return plan.head;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let cutoff = iso_secs(now.saturating_sub(secs));
        let sql = format!(
            "SELECT VALUE id FROM _repl_log WHERE at < <datetime>\"{cutoff}\" ORDER BY id DESC LIMIT 1;"
        );
        for (node, url) in &plan.copies {
            let Ok(Ok(conn)) =
                tokio::time::timeout(crate::layout::PROBE_DIAL, self.cluster.conn(node, url)).await
            else {
                continue;
            };
            let value = match tokio::time::timeout(
                crate::layout::PROBE_DIAL,
                crate::link::query_json(&conn, &plan.namespace, &plan.database, &sql),
            )
            .await
            {
                Ok(Ok(value)) => value,
                _ => continue,
            };
            return first_lsn(&value).unwrap_or(0);
        }
        0
    }

    /// The job ended. At `to` the copy is `in_sync` again: every entry after
    /// `to` is already queued behind the job on its lane. On error it stays
    /// `lagging` for the probe. `refused` stays refused. A `failed` copy that
    /// reached `to` was rebuilt and is a live target again.
    async fn finish(
        &self,
        set_id: &str,
        node: &str,
        to: i64,
        result: anyhow::Result<i64>,
    ) -> anyhow::Result<()> {
        match result {
            Ok(reached) => {
                let revive = {
                    let mut sets = self.sets.lock().await;
                    if let Some(copy) = sets
                        .get_mut(set_id)
                        .and_then(|set| set.copies.get_mut(node))
                    {
                        copy.catching = false;
                        copy.applied = copy.applied.max(reached.max(to));
                        // `refused` stays out until its own repair. A `failed`
                        // copy that reached `to` was rebuilt from the reference
                        // and is a live target again (divergence.md step 3).
                        if copy.state == "refused" {
                            false
                        } else {
                            copy.state = "in_sync".to_string();
                            copy.behind_since = None;
                            true
                        }
                    } else {
                        false
                    }
                };
                self.clear_backoff(set_id, node).await;
                if revive {
                    store::set_copy_state(self.cluster.pool(), set_id, node, "in_sync").await?;
                }
                if reached >= to {
                    self.retain_scheduled(set_id).await;
                }
                Ok(())
            }
            Err(err) => {
                {
                    let mut sets = self.sets.lock().await;
                    if let Some(copy) = sets
                        .get_mut(set_id)
                        .and_then(|set| set.copies.get_mut(node))
                    {
                        copy.catching = false;
                        if !refused_or_failed(&copy.state) {
                            copy.state = "lagging".to_string();
                        }
                    }
                }
                self.back_off(set_id, node).await;
                if transport(&err) {
                    self.cluster.disconnect(node).await;
                }
                Err(err)
            }
        }
    }

    async fn clear_backoff(&self, set_id: &str, node: &str) {
        self.backoff
            .lock()
            .await
            .remove(&(set_id.to_string(), node.to_string()));
    }

    async fn back_off(&self, set_id: &str, node: &str) {
        let key = (set_id.to_string(), node.to_string());
        let base = self.cluster.config().probe;
        let mut backoff = self.backoff.lock().await;
        let failures = backoff.get(&key).map(|(n, _)| *n).unwrap_or(0) + 1;
        backoff.insert(
            key,
            (
                failures,
                Instant::now() + crate::layout::backoff_delay(base, failures),
            ),
        );
    }
}

async fn mark_lagging(
    cluster: &Cluster,
    sets: &Mutex<HashMap<String, SetRt>>,
    lagged_at: &Mutex<HashMap<String, i64>>,
    set_id: &str,
    node: &str,
    lsn: i64,
) -> anyhow::Result<()> {
    {
        let mut sets = sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            if let Some(copy) = set.copies.get_mut(node) {
                copy.state = "lagging".to_string();
            }
        }
    }
    store::set_copy_state(cluster.pool(), set_id, node, "lagging").await?;
    lagged_at
        .lock()
        .await
        .entry(node.to_string())
        .or_insert(lsn);
    Ok(())
}

/// Tag of the empty entry that fills an lsn every copy rejected while a newer
/// lsn was already issued. An owner's `lost` never receives it.
pub const HOLE_TAG: &str = "hole";

/// Removes an lsn from its set's `unsettled` when the write that issued it ends,
/// on any path, including a caller that stops waiting.
struct Unsettle {
    sets: Sets,
    set_id: String,
    lsn: i64,
}

impl Drop for Unsettle {
    fn drop(&mut self) {
        let (set_id, lsn) = (std::mem::take(&mut self.set_id), self.lsn);
        if let Ok(mut sets) = self.sets.try_lock() {
            if let Some(set) = sets.get_mut(&set_id) {
                set.unsettled.remove(&lsn);
            }
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // No runtime (sync teardown): the set goes away with the writer.
            return;
        };
        let sets = Arc::clone(&self.sets);
        handle.spawn(async move {
            if let Some(set) = sets.lock().await.get_mut(&set_id) {
                set.unsettled.remove(&lsn);
            }
        });
    }
}

/// One copy's reply, polled by the write (or by `settle_late`) instead of a task.
fn await_reply(
    node: String,
    reply_rx: oneshot::Receiver<Result<ApplyReply, SendError>>,
) -> impl Future<Output = (String, Result<ApplyReply, SendError>)> + Send {
    async move {
        let result = reply_rx
            .await
            .unwrap_or_else(|_| Err(SendError::Transport(anyhow::anyhow!("lane closed"))));
        (node, result)
    }
}

fn refused_or_failed(state: &str) -> bool {
    state == "refused" || state == "failed"
}

async fn fail_at(cluster: &Cluster, sets: &Sets, set_id: &str, node: &str, common: Option<i64>) {
    {
        let mut sets = sets.lock().await;
        if let Some(copy) = sets
            .get_mut(set_id)
            .and_then(|set| set.copies.get_mut(node))
        {
            copy.state = "failed".to_string();
            if common.is_some() {
                copy.common = common;
            }
        }
    }
    let _ = store::set_copy_state(cluster.pool(), set_id, node, "failed").await;
}

/// In-flight counters are per copy: one set on one node.
pub(crate) fn copy_slot(set_id: &str, node: &str) -> String {
    format!("{set_id}|{node}")
}

/// What a lane needs to send to its copy.
#[derive(Clone)]
struct LaneCopy {
    cluster: Cluster,
    namespace: String,
    database: String,
    node_id: String,
    url: String,
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    slot: String,
    sends: Arc<AtomicU64>,
    inflight: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    applied: Arc<Notify>,
}

fn spawn_lane(
    cluster: Cluster,
    namespace: String,
    database: String,
    node_id: String,
    url: String,
    slot: String,
    mut rx: mpsc::UnboundedReceiver<Job>,
    sends: Arc<AtomicU64>,
    inflight: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    applied: Arc<Notify>,
) {
    let lane = LaneCopy {
        cluster,
        namespace,
        database,
        node_id,
        url,
        slot,
        sends,
        inflight,
        peak,
        applied,
    };
    tokio::spawn(async move {
        while let Some(job) = rx.recv().await {
            match job {
                Job::Entry { entry, reply } => {
                    let fence = entry.fence;
                    let result = lane.send(entry, fence).await;
                    let _ = reply.send(result);
                }
                Job::CatchUp(job) => {
                    let result = lane.catch_up(&job).await;
                    let _ = job.reply.send(result);
                }
            }
        }
    });
}

impl LaneCopy {
    fn leave_send(&self) {
        leave(&self.inflight);
        self.applied.notify_waiters();
    }

    /// One guarded write, counted as in flight. `writer_fence` passes the
    /// fence check; the entry keeps its own fence.
    async fn send(&self, entry: Arc<Entry>, writer_fence: i64) -> Result<ApplyReply, SendError> {
        enter(&self.inflight, &self.peak);
        self.sends.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "fault")]
        self.cluster.count_send(&self.slot);
        #[cfg(feature = "fault")]
        let fault = self.cluster.take_fault(&self.slot);
        #[cfg(feature = "fault")]
        match fault {
            Some(Fault::DropConnection) => {
                self.leave_send();
                return Err(SendError::Transport(anyhow::anyhow!(
                    "connection reset (fault)"
                )));
            }
            Some(Fault::DropConnectionSlowOnce) => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.leave_send();
                return Err(SendError::Transport(anyhow::anyhow!(
                    "connection reset (fault)"
                )));
            }
            Some(Fault::RejectBodySlowOnce) => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.leave_send();
                return Err(SendError::Body(anyhow::anyhow!(
                    "the copy rejected the body (fault, slow)"
                )));
            }
            Some(Fault::RejectBodyOnce | Fault::RejectBodyAlways) => {
                self.leave_send();
                return Err(SendError::Body(anyhow::anyhow!(
                    "the copy rejected the body (fault)"
                )));
            }
            Some(Fault::ResourceOnce) => {
                self.leave_send();
                return Err(SendError::Resource(anyhow::anyhow!(
                    "no space left on device (fault)"
                )));
            }
            Some(Fault::DropReplyOnce) | None => {}
            Some(Fault::HoldSend) => {
                self.cluster.note_hold(&self.slot);
                while self.cluster.peek_fault(&self.slot) == Some(Fault::HoldSend) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        let apply = tokio::spawn({
            let lane = self.clone();
            let entry = Arc::clone(&entry);
            async move {
                let conn = lane
                    .cluster
                    .conn(&lane.node_id, &lane.url)
                    .await
                    .map_err(SendError::Transport)?;
                crate::link::apply(&conn, &lane.namespace, &lane.database, &entry, writer_fence)
                    .await
            }
        });
        let result = match tokio::time::timeout(Duration::from_secs(8), apply).await {
            Ok(Ok(result)) => result,
            Ok(Err(err)) => Err(SendError::Transport(anyhow::anyhow!(err))),
            Err(_) => {
                self.cluster.disconnect(&self.node_id).await;
                Err(SendError::Transport(anyhow::anyhow!("timed out")))
            }
        };
        self.leave_send();
        #[cfg(feature = "fault")]
        if fault == Some(Fault::DropReplyOnce) {
            // The copy applied it; the writer never hears back.
            let _ = result;
            return Err(SendError::Transport(anyhow::anyhow!(
                "connection reset (fault, after apply)"
            )));
        }
        result
    }

    /// Bring this copy to `job.to`: read its position, then `_repl_log` from
    /// the source after it, at most `REPL_CATCHUP_BATCH` entries per range
    /// read, and send each slice before reading the next. A copy at 0 (new or
    /// wiped) gets the replication tables, then the owner schema, then replays
    /// from 1.
    async fn catch_up(&self, job: &CatchUp) -> anyhow::Result<i64> {
        // Drop the previous job's ranges for this set. Production does not
        // compile the log; under `fault` only the current job is kept.
        #[cfg(feature = "fault")]
        job.reads
            .lock()
            .await
            .insert(job.set_id.clone(), Vec::new());
        let conn = self.cluster.conn(&self.node_id, &self.url).await?;
        let (mut applied, mut fence) =
            crate::link::state_of(&conn, &self.namespace, &self.database).await?;
        if !job.rebuild {
            if applied == 0 {
                crate::link::ensure(&conn, &self.namespace, &self.database).await?;
                if !job.schema.is_empty() {
                    crate::link::raw(
                        &conn,
                        &self.namespace,
                        &self.database,
                        &crate::layout::join_schema(&job.schema),
                    )
                    .await
                    .context("catch-up schema")?;
                }
            }
            if applied >= job.to {
                return Ok(applied);
            }
        }
        let (source_node, source_url, _) = match job.source.clone() {
            Some(source) => source,
            None if job.shard => anyhow::bail!("no catch-up source"),
            None => anyhow::bail!("no other copy to catch up from"),
        };
        let source = match self.cluster.conn(&source_node, &source_url).await {
            Ok(conn) => conn,
            Err(err) if job.shard => {
                let _ = err;
                anyhow::bail!("no catch-up source");
            }
            Err(err) => return Err(err.context("catch-up source")),
        };
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        let mut waiting_since: Option<Instant> = None;
        let mut snapshotted = false;
        let mut to = job.to;
        let remembered = job
            .source
            .as_ref()
            .map(|(_, _, applied)| *applied)
            .unwrap_or(0);
        if job.rebuild {
            // The copy is ahead, or its fence disagrees. Drop that database
            // and import the reference before any replay. `needed` is 0: the
            // reference is the history, even when this copy's tip is higher.
            let (l0, l0_fence) = self.snapshot(job, &source, &source_url, 0).await?;
            applied = l0;
            fence = l0_fence;
            snapshotted = true;
            let (now, _) = crate::link::state_of(&source, &self.namespace, &self.database)
                .await
                .context("rebuild source after snapshot")?;
            if now > to {
                to = now;
            }
        }
        while applied < to {
            // Subscribe before the source read so an apply on the source
            // during that read cannot be missed.
            let wait = self.applied.notified();
            tokio::pin!(wait);
            if job.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            let from = applied + 1;
            let end = applied.saturating_add(batch).min(to);
            #[cfg(feature = "fault")]
            job.reads
                .lock()
                .await
                .entry(job.set_id.clone())
                .or_default()
                .push((from, end));
            let value = crate::link::query_json(
                &source,
                &self.namespace,
                &self.database,
                &format!("SELECT * FROM _repl_log:{from}..={end};"),
            )
            .await
            .context("catch-up source read")?;
            let mut moved = false;
            for entry in crate::layout::entries_from_log(&value, fence) {
                if entry.lsn != applied + 1 {
                    break;
                }
                let entry = Arc::new(entry);
                match self.send(Arc::clone(&entry), job.writer_fence).await {
                    Ok(reply) if matches!(reply.status, ApplyStatus::Ok | ApplyStatus::Already) => {
                        applied = entry.lsn;
                        fence = entry.fence;
                        moved = true;
                    }
                    Ok(reply) => {
                        anyhow::bail!("catch-up at lsn {} replied {:?}", entry.lsn, reply.status)
                    }
                    Err(err) if err.is_transport() || err.is_resource() => {
                        return Err(anyhow::Error::from(err).context("catch-up send"));
                    }
                    Err(err) => {
                        job.rejected.fetch_add(1, Ordering::Relaxed);
                        return Err(anyhow::Error::from(err)
                            .context(format!("catch-up refused at lsn {}", entry.lsn)));
                    }
                }
            }
            if moved {
                waiting_since = None;
                continue;
            }
            // Empty read: the job's `source_applied` can be stale. Ask the
            // source what it has actually applied (one row). If it already
            // holds `from`, the log row was trimmed — snapshot. Otherwise
            // `from` is still in flight.
            let (source_now, _) = crate::link::state_of(&source, &self.namespace, &self.database)
                .await
                .context("catch-up source state")?;
            // The writer's view of the source can sit ahead of the row. A real
            // `L0` below `from` then refuses the snapshot before the target is
            // touched. A view that is merely behind is corrected by this read.
            if from <= source_now || from <= remembered {
                if snapshotted {
                    anyhow::bail!("catch-up source log has no entry {from}, even after a snapshot");
                }
                let (l0, l0_fence) = self.snapshot(job, &source, &source_url, from).await?;
                snapshotted = true;
                applied = l0;
                fence = l0_fence;
                waiting_since = None;
                let (now, _) = crate::link::state_of(&source, &self.namespace, &self.database)
                    .await
                    .context("catch-up source after snapshot")?;
                if now > to {
                    to = now;
                }
                continue;
            }
            // The writer issued `from` and it is still in flight on the source:
            // wait for it.
            let since = *waiting_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= SOURCE_WAIT {
                anyhow::bail!("catch-up source has no entry {from}");
            }
            let left = SOURCE_WAIT.saturating_sub(since.elapsed());
            tokio::select! {
                _ = &mut wait => {}
                _ = tokio::time::sleep(left) => {}
            }
        }
        Ok(applied)
    }
}

impl LaneCopy {
    /// Rebuild this copy from `source` (recover.md step 2): take a build slot
    /// on this node, read `L0` and its fence on the source, export the
    /// source, recreate this copy's database empty, import, and set
    /// `_repl:state` to `L0`. The caller then catches up after `L0`. Writes
    /// may continue during the export; replaying after `L0` covers what it
    /// already holds, because every body gives the same result twice.
    async fn snapshot(
        &self,
        job: &CatchUp,
        source: &crate::link::Conn,
        source_url: &str,
        needed: i64,
    ) -> anyhow::Result<(i64, i64)> {
        let _slot = self.cluster.build_slot(&self.node_id).await;
        let (l0, l0_fence) = crate::link::state_of(source, &self.namespace, &self.database)
            .await
            .context("snapshot L0")?;
        // The writer's memory of the source can be stale (it was wiped too).
        // A source that has not applied the entry this copy needs cannot
        // rebuild it, and must never move it back: refuse before touching it.
        if l0 < needed {
            anyhow::bail!("snapshot source is at {l0}, below the needed entry {needed}");
        }
        self.cluster.note_snapshot();
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::L0)
            .await;
        let dump = crate::http::export(
            self.cluster.config(),
            source_url,
            &self.namespace,
            &self.database,
        )
        .await
        .context("snapshot export")?;
        self.cluster.note_dump(dump.len());
        // A commit set reports the extra tail while those rows are still on
        // the copy. The export hold is after the call, and `REMOVE DATABASE`
        // is after the hold (divergence.md step 4).
        report_lost(self, job).await?;
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::Export)
            .await;
        // Never import over rows: the target database is recreated empty.
        let conn = self.cluster.conn(&self.node_id, &self.url).await?;
        let ns = crate::guard::quote_ident(&self.namespace);
        let db = crate::guard::quote_ident(&self.database);
        crate::link::exec(
            &conn,
            &format!("USE NS {ns}; REMOVE DATABASE IF EXISTS {db}; DEFINE DATABASE {db};"),
        )
        .await
        .context("snapshot recreate")?;
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::Empty)
            .await;
        crate::http::import(
            self.cluster.config(),
            &self.url,
            &self.namespace,
            &self.database,
            dump,
        )
        .await
        .context("snapshot import")?;
        crate::link::raw(
            &conn,
            &self.namespace,
            &self.database,
            &format!(
                "UPSERT _repl:state SET applied_lsn = {l0}, applied_fence = {l0_fence}, fence = {};",
                job.writer_fence
            ),
        )
        .await
        .context("snapshot position")?;
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::State)
            .await;
        Ok((l0, l0_fence))
    }
}

fn no_catch_up_source(err: &anyhow::Result<i64>) -> bool {
    match err {
        Err(err) => format!("{err:#}").contains("no catch-up source"),
        Ok(_) => false,
    }
}

fn enter(inflight: &AtomicU32, peak: &AtomicU32) {
    let now = inflight.fetch_add(1, Ordering::Relaxed) + 1;
    peak.fetch_max(now, Ordering::Relaxed);
}

fn leave(inflight: &AtomicU32) {
    inflight.fetch_sub(1, Ordering::Relaxed);
}

/// Stable text for `INFO FOR DB`, so key order does not look like a change.
fn normalize_info(value: &serde_json::Value) -> String {
    fn sort(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for key in keys {
                    out.insert(key.clone(), sort(&map[key]));
                }
                serde_json::Value::Object(out)
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(sort).collect())
            }
            other => other.clone(),
        }
    }
    sort(value).to_string()
}

/// Tags on this copy after the common point. `hole` is skipped. A plain set
/// and a catch-up that is not a rebuild do not call the owner.
async fn report_lost(lane: &LaneCopy, job: &CatchUp) -> anyhow::Result<()> {
    if !job.rebuild || !job.commit {
        return Ok(());
    }
    let (Some(common), Some(owner)) = (job.common, job.owner.clone()) else {
        return Ok(());
    };
    let conn = lane.cluster.conn(&lane.node_id, &lane.url).await?;
    let value = crate::link::query_json(
        &conn,
        &lane.namespace,
        &lane.database,
        "SELECT * FROM _repl_log;",
    )
    .await
    .context("extra tail")?;
    let tags: Vec<String> = crate::layout::entries_from_log(&value, 0)
        .into_iter()
        .filter(|entry| entry.lsn > common && entry.tag != HOLE_TAG)
        .map(|entry| entry.tag)
        .collect();
    owner.lost(&job.set_id, &tags).await.context("lost")?;
    Ok(())
}

fn spawn_renew(
    cluster: Cluster,
    lease: String,
    holder: String,
    lease_until: Arc<Mutex<f64>>,
    stopped: Arc<AtomicBool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(cluster.config().renew).await;
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            let secs = cluster.config().lease.as_secs_f64();
            match store::claim_lease(cluster.pool(), &lease, &holder, secs).await {
                Ok(Some((_, until))) => *lease_until.lock().await = until,
                Ok(None) => {
                    stopped.store(true, Ordering::Relaxed);
                    break;
                }
                Err(_) => {
                    stopped.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    })
}

fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn iso_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso_secs(secs)
}

fn iso_secs(secs: i64) -> String {
    let (y, m, d, hh, mm, ss) = civil(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

struct TrimPlan {
    namespace: String,
    database: String,
    commit: bool,
    head: i64,
    trimmed: i64,
    floor: i64,
    copies: Vec<(String, String)>,
}

/// The lsn in a `SELECT VALUE id` result. `None` when the range is empty.
fn first_lsn(value: &serde_json::Value) -> Option<i64> {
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
        serde_json::Value::Array(rows) => rows.iter().find_map(first_lsn),
        serde_json::Value::Object(map) => map
            .get("id")
            .and_then(first_lsn)
            .or_else(|| map.get("Number").and_then(first_lsn)),
        serde_json::Value::Bool(_) => None,
    }
}

/// Days from Unix epoch to a civil date. Howard Hinnant's algorithm.
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let ss = secs.rem_euclid(86_400) as u32;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32, ss / 3600, (ss / 60) % 60, ss % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_down_node_is_not_in_service() {
        assert!(node_live("up"));
        assert!(node_live("suspect"));
        assert!(node_live("draining"));
        assert!(!node_live("down"));
        assert!(!node_live("removed"));
    }

    #[test]
    fn a_failed_state_read_is_not_an_empty_copy() {
        assert_eq!(
            state_answer(Ok(Some((5, 1, 2)))),
            Some((5, 1, true)),
            "a stored row is an answer"
        );
        assert_eq!(
            state_answer(Ok(None)),
            Some((0, 0, false)),
            "no row yet is applied 0 with nothing to fence"
        );
        assert_eq!(
            state_answer(Err(anyhow::anyhow!("The database 'x' does not exist"))),
            Some((0, 0, false)),
            "a database that does not exist yet is no row"
        );
        assert_eq!(
            state_answer(Err(anyhow::anyhow!(
                "An error occurred: Throw on `THROW \"state-fail\"`"
            ))),
            None,
            "a statement error is not applied 0"
        );
    }

    #[test]
    fn read_set_is_a_quorum_and_skips_a_lagging_reference() {
        assert_eq!(read_set_need(1, 2), 2, "ack 1 takeover reads every copy");
        assert_eq!(read_set_need(1, 1), 1);
        assert_eq!(read_set_need(2, 2), 1);
        assert_eq!(read_set_need(2, 3), 2);
        assert_eq!(read_set_need(1, 0), 0);
        let read = vec![
            Seen {
                node: "a".into(),
                url: String::new(),
                applied: 4,
                applied_fence: 1,
                pg_state: "in_sync".into(),
                row: true,
            },
            Seen {
                node: "b".into(),
                url: String::new(),
                applied: 9,
                applied_fence: 1,
                pg_state: "lagging".into(),
                row: true,
            },
        ];
        assert_eq!(reference_of(1, 2, &read, false).unwrap().node, "a");
        assert_eq!(reference_of(2, 2, &read, false).unwrap().node, "a");
        assert_eq!(
            reference_of(1, 2, &read, true).unwrap().node,
            "b",
            "a shard keeps the higher tip even when Postgres says lagging"
        );
        let behind = vec![
            read[0].clone(),
            Seen {
                applied: 3,
                ..read[1].clone()
            },
        ];
        assert_eq!(
            reference_of(1, 2, &behind, true).unwrap().node,
            "a",
            "a lagging copy that is actually behind still loses"
        );
        let refused = vec![
            read[0].clone(),
            Seen {
                pg_state: "refused".into(),
                ..read[1].clone()
            },
        ];
        assert_eq!(reference_of(1, 2, &refused, true).unwrap().node, "a");
        let tie = vec![
            Seen {
                applied: 9,
                applied_fence: 1,
                ..read[0].clone()
            },
            Seen {
                applied: 9,
                applied_fence: 2,
                ..read[1].clone()
            },
        ];
        assert_eq!(
            reference_of(1, 2, &tie, true).unwrap().node,
            "b",
            "at the same lsn the higher fence wins"
        );
    }

    #[test]
    fn a_shorter_log_matches_every_fence() {
        let reference = BTreeMap::from([(1, 1), (2, 1), (3, 1), (4, 2)]);
        let prefix = BTreeMap::from([(1, 1), (2, 1), (3, 1)]);
        assert!(
            same_log_prefix(&reference, &prefix, 3),
            "a leading slice is a prefix"
        );
        let inside = BTreeMap::from([(1, 1), (2, 9), (3, 1)]);
        assert!(
            !same_log_prefix(&reference, &inside, 3),
            "a matching tip does not cover lsn 2"
        );
        let hole = BTreeMap::from([(1, 1), (3, 1)]);
        assert!(
            !same_log_prefix(&reference, &hole, 3),
            "a missing lsn is not a prefix"
        );
        let reference_hole = BTreeMap::from([(1, 1), (3, 1), (4, 2)]);
        assert!(
            !same_log_prefix(&reference_hole, &prefix, 3),
            "a missing reference row is not a prefix"
        );
        assert!(same_log_prefix(&reference, &BTreeMap::new(), 0));
    }

    #[test]
    fn resend_wait_doubles_up_to_probe() {
        let cap = Duration::from_secs(1);
        assert_eq!(FIRST_RESEND.min(cap), Duration::from_millis(50));
        assert_eq!(
            grow_resend_wait(Duration::from_millis(50), cap),
            Duration::from_millis(100)
        );
        assert_eq!(
            grow_resend_wait(Duration::from_millis(500), cap),
            Duration::from_secs(1)
        );
        assert_eq!(
            grow_resend_wait(Duration::from_secs(1), cap),
            Duration::from_secs(1)
        );
        assert_eq!(
            FIRST_RESEND.min(Duration::from_millis(20)),
            Duration::from_millis(20)
        );
    }

    fn set_with_unsettled(set_id: &str, lsn: i64) -> SetRt {
        SetRt {
            row: SetRow {
                set_id: set_id.to_string(),
                pool: "search".into(),
                namespace: "ns".into(),
                database: "db".into(),
                copies: 1,
                ack: 1,
                lease: "l".into(),
            },
            head: lsn,
            head_fence: 1,
            trimmed: 0,
            occupied: BTreeSet::new(),
            unsettled: BTreeSet::from([lsn]),
            copies: HashMap::new(),
            unseen: HashSet::new(),
            schema: Vec::new(),
            shard: false,
            commit: false,
        }
    }

    /// `try_lock` succeeds: Drop clears `unsettled` without a runtime.
    #[test]
    fn unsettle_drop_clears_when_lock_is_free() {
        let sets: Sets = Arc::new(Mutex::new(HashMap::from([(
            "s".to_string(),
            set_with_unsettled("s", 1),
        )])));
        drop(Unsettle {
            sets: Arc::clone(&sets),
            set_id: "s".into(),
            lsn: 1,
        });
        assert!(
            sets.try_lock()
                .unwrap()
                .get("s")
                .unwrap()
                .unsettled
                .is_empty(),
            "free lock must clear unsettled"
        );
    }

    /// Lock busy and no Tokio runtime: Drop must not panic (`tokio::spawn`
    /// would). The entry stays; the set goes away with the writer.
    #[test]
    fn unsettle_drop_outside_runtime_does_not_panic() {
        let sets: Sets = Arc::new(Mutex::new(HashMap::from([(
            "s".to_string(),
            set_with_unsettled("s", 1),
        )])));
        let held = sets.try_lock().expect("lock");
        drop(Unsettle {
            sets: Arc::clone(&sets),
            set_id: "s".into(),
            lsn: 1,
        });
        drop(held);
        assert!(
            sets.try_lock()
                .unwrap()
                .get("s")
                .unwrap()
                .unsettled
                .contains(&1),
            "no runtime: leave the unsettled entry"
        );
    }

    /// Lock busy on a runtime: Drop spawns and clears once the lock is free.
    #[tokio::test]
    async fn unsettle_drop_spawns_when_lock_is_busy() {
        let sets: Sets = Arc::new(Mutex::new(HashMap::from([(
            "s".to_string(),
            set_with_unsettled("s", 1),
        )])));
        let held = sets.lock().await;
        drop(Unsettle {
            sets: Arc::clone(&sets),
            set_id: "s".into(),
            lsn: 1,
        });
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            {
                let sets = sets.lock().await;
                if sets.get("s").unwrap().unsettled.is_empty() {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "spawn never cleared unsettled");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[test]
    fn enter_tracks_peak_without_a_map() {
        let inflight = AtomicU32::new(0);
        let peak = AtomicU32::new(0);
        enter(&inflight, &peak);
        enter(&inflight, &peak);
        assert_eq!(inflight.load(Ordering::Relaxed), 2);
        assert_eq!(peak.load(Ordering::Relaxed), 2);
        leave(&inflight);
        leave(&inflight);
        assert_eq!(inflight.load(Ordering::Relaxed), 0);
        assert_eq!(peak.load(Ordering::Relaxed), 2);
    }
}

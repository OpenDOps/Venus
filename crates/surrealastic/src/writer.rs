//! One fenced writer. One queue per set. One entry in flight per copy.
//! Catch-up runs on the same per-copy lane as live writes, so a copy never has
//! two entries in flight and a live entry waits behind the catch-up it needs.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeSet, HashMap};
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
fn state_answer(
    result: anyhow::Result<Option<(i64, i64, i64)>>,
) -> Option<(i64, i64, bool)> {
    match result {
        Ok(Some((applied, applied_fence, _))) => Some((applied, applied_fence, true)),
        Ok(None) => Some((0, 0, false)),
        Err(err) if missing_target(&err) => Some((0, 0, false)),
        Err(_) => None,
    }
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
    row: bool,
}

/// Whether a shard copy is a prefix of the reference's log.
enum Prefix {
    Yes,
    /// Tip fence differs: step 7 repairs the copy, not the claim.
    Divergent,
    /// The reference could not be read at all.
    ReferenceGone,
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
    let enough = if ack > 1 {
        others >= need
    } else {
        others > 0
    };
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
}

struct SetRt {
    row: SetRow,
    head: i64,
    head_fence: i64,
    /// Lsns that committed on fewer than `ack` copies and are not settled.
    /// No new lsn is issued for this set while any is (recover.md step 3).
    occupied: BTreeSet<i64>,
    /// Lsns issued and not yet resolved. A successor whose copies answer `gap`
    /// waits while an earlier lsn here may still become a hole (step 4).
    unsettled: BTreeSet<i64>,
    copies: HashMap<String, CopyRt>,
    /// Owner plus layout DDL. Applied when catch-up replays a wiped copy from 1.
    schema: Vec<String>,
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
    /// `divergent` and other guard replies: repaired elsewhere (step 6).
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
            owner: None,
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
        let read = if copies.is_empty() {
            Vec::new()
        } else {
            self.fence_read_set(&set, &copies).await?
        };
        let shard = crate::layout::is_shard_set(self.cluster.pool(), &set_id).await?;
        let reference = reference_of(set.ack, copies.len(), &read, shard);
        let (mut head, mut head_fence) = reference
            .map(|row| (row.applied, row.applied_fence))
            .unwrap_or((0, 0));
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
                },
            );
        }
        self.sets.lock().await.insert(
            set_id.clone(),
            SetRt {
                row: set.clone(),
                head,
                head_fence,
                occupied: BTreeSet::new(),
                unsettled: BTreeSet::new(),
                copies: copy_rt,
                schema: Vec::new(),
            },
        );
        // A copy at the chosen head is a live target again, even if the
        // previous writer left it `lagging` after a lost reply (H4). Done
        // before the fill so catch-up reads that copy, not a lower `in_sync`.
        self.promote_at_head(&set_id, &read, head, head_fence).await;
        self.quarantine_divergent_tips(&set_id, &read, head, head_fence)
            .await;
        let mut fill_failed = false;
        for row in &read {
            if row.applied >= head || refused_or_failed(&row.pg_state) {
                continue;
            }
            if shard {
                match self.prefix_of(&set, reference, row).await {
                    // Repaired from the commit set (step 7), not from the log.
                    Prefix::Divergent => continue,
                    Prefix::ReferenceGone => {
                        fill_failed = true;
                        break;
                    }
                    Prefix::Yes => {}
                }
            }
            if let Err(err) = self.catch_up_copy(&set_id, &row.node).await {
                if !shard {
                    return Err(err);
                }
                // Whose failure is it? A live reference keeps its tip: the
                // copy being filled is left `lagging` and the probe retries
                // (N1). Only a reference that stopped answering abandons the
                // tip: continue from the remaining copies and leave replay
                // from `_layout_commit` to step 7.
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
        Ok(())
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

    /// A read-set copy at the head lsn but under a different fence holds a
    /// divergent tip. It is not a target and not a catch-up source: `failed`,
    /// until step 6 (step 7 for a shard) repairs it (N3).
    async fn quarantine_divergent_tips(&self, set_id: &str, read: &[Seen], head: i64, head_fence: i64) {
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
    /// so the probe and the readers leave it for step 7 instead of flapping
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
                let divergent = row.applied > head
                    || (row.applied == head && row.applied_fence != head_fence);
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

    /// Answers, then the fence write, then a re-read. A copy whose `applied_lsn`
    /// moved is read again. Returns only once every copy in the set shows this
    /// fence and the same `applied_lsn` the fence write saw.
    ///
    /// `ack` 1 (takeover only) retries a copy that missed a pass. A copy is
    /// unreachable after `STATE_MISS` failures, and only once someone else
    /// answered: a down node does not block, a one-shot miss does not drop
    /// the acked tip. Live writes still return on one commit.
    async fn fence_read_set(&self, set: &SetRow, copies: &[store::CopyRow]) -> anyhow::Result<Vec<Seen>> {
        let mut misses: HashMap<String, u32> = HashMap::new();
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            let mut seen = Vec::new();
            for copy in copies {
                let Ok(conn) = self.cluster.conn(&copy.node_id, &copy.url).await else {
                    *misses.entry(copy.node_id.clone()).or_insert(0) += 1;
                    continue;
                };
                let Some((applied, applied_fence, row)) = state_answer(
                    crate::link::repl_state_row(&conn, &set.namespace, &set.database).await,
                ) else {
                    *misses.entry(copy.node_id.clone()).or_insert(0) += 1;
                    continue;
                };
                misses.remove(&copy.node_id);
                seen.push(Seen {
                    node: copy.node_id.clone(),
                    url: copy.url.clone(),
                    applied,
                    applied_fence,
                    pg_state: copy.state.clone(),
                    row,
                });
            }
            let unreachable = if seen.is_empty() {
                0
            } else {
                copies
                    .iter()
                    .filter(|copy| misses.get(&copy.node_id).copied().unwrap_or(0) >= STATE_MISS)
                    .count()
            };
            let need = if set.ack > 1 {
                read_set_need(set.ack, copies.len())
            } else {
                copies.len().saturating_sub(unreachable)
            };
            if seen.len() < need {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            let mut confirmed = Vec::with_capacity(seen.len());
            let mut again = false;
            for row in &seen {
                if !row.row {
                    confirmed.push(row.clone());
                    continue;
                }
                let Ok(conn) = self.cluster.conn(&row.node, &row.url).await else {
                    again = true;
                    break;
                };
                if let Err(err) = crate::link::advance_fence(
                    &conn,
                    &set.namespace,
                    &set.database,
                    self.fence,
                    row.applied,
                )
                .await
                {
                    if missing_target(&err) {
                        confirmed.push(Seen {
                            row: false,
                            applied: 0,
                            applied_fence: 0,
                            ..row.clone()
                        });
                        continue;
                    }
                    again = true;
                    break;
                }
                let read = match crate::link::repl_state_row(&conn, &set.namespace, &set.database)
                    .await
                {
                    Ok(read) => read,
                    Err(err) if missing_target(&err) => None,
                    Err(_) => {
                        again = true;
                        break;
                    }
                };
                let Some((applied, applied_fence, fence)) = read else {
                    again = true;
                    break;
                };
                if fence > self.fence {
                    self.stopped.store(true, Ordering::Relaxed);
                    anyhow::bail!("fenced");
                }
                if applied != row.applied || fence != self.fence {
                    again = true;
                    break;
                }
                confirmed.push(Seen {
                    node: row.node.clone(),
                    url: row.url.clone(),
                    applied,
                    applied_fence,
                    pg_state: row.pg_state.clone(),
                    row: true,
                });
            }
            if again || confirmed.len() != seen.len() {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            return Ok(confirmed);
        }
    }

    /// A shard copy is only behind when the reference's log at its tip carries
    /// the same fence. A different fence there is divergence (step 7). A
    /// reference that cannot be read is not "not a prefix": the claim falls
    /// back instead of keeping a head it cannot serve (recover-5 N4).
    async fn prefix_of(&self, set: &SetRow, reference: Option<&Seen>, behind: &Seen) -> Prefix {
        if behind.applied == 0 {
            return Prefix::Yes;
        }
        let Some(reference) = reference else {
            return Prefix::ReferenceGone;
        };
        let Ok(conn) = self.cluster.conn(&reference.node, &reference.url).await else {
            return Prefix::ReferenceGone;
        };
        match crate::link::log_fence(&conn, &set.namespace, &set.database, behind.applied).await {
            Ok(fence) if fence == Some(behind.applied_fence) => Prefix::Yes,
            Ok(_) => Prefix::Divergent,
            Err(_) => Prefix::ReferenceGone,
        }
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
            if let Err(err) = self.catch_up_copy(set_id, &node).await {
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
    pub(crate) async fn catch_up_copy(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        match self.mover.start(set_id, node).await? {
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
        let _ = self.mover.start(set_id, node).await?;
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
        self.owner = Some(owner);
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
            // Subscribe before the lock so a `settle` notify cannot be missed
            // between seeing `occupied` and waiting.
            let wait = self.mover.gate.notified();
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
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
                    if let Err(mark_err) = self.mark_lagging(set_id, &node, entry.lsn).await {
                        eprintln!(
                            "surrealastic: mark_lagging {set_id} {node} lsn {}: {mark_err:#}",
                            entry.lsn
                        );
                    }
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
            }
            if pending > 0 {
                self.settle_late(set_id, entry.lsn, replies);
            }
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
    fn settle_late<F>(&self, set_id: &str, lsn: i64, mut replies: FuturesUnordered<F>)
    where
        F: Future<Output = (String, Result<ApplyReply, SendError>)> + Send + 'static,
    {
        let mover = self.mover.clone();
        let set_id = set_id.to_string();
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
                    Ok(_) => false,
                    Err(SendError::Transport(_)) => true,
                    Err(SendError::Resource(_)) => false,
                    // Rejected the body another copy committed.
                    Err(SendError::Body(_)) => {
                        mover.mark_refused(&set_id, &node).await;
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
            let _ = self.start(set_id, &node).await;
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
                for (node, _) in refusing.drain(..) {
                    self.mark_refused(set_id, &node).await;
                }
            }
            if committed.len() >= ack {
                self.settle(set_id, lsn).await;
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
                // Not enough copies left to ack. A repaired copy (step 6)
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
                                match self.start(set_id, &node).await {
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
                        let _ = mark_lagging(
                            &self.cluster,
                            &self.sets,
                            &self.lagged_at,
                            set_id,
                            &node,
                            lsn,
                        )
                        .await;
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
            if self.start(set_id, node).await.is_err() {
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
    ) -> anyhow::Result<Option<oneshot::Receiver<anyhow::Result<()>>>> {
        if self.stopped.load(Ordering::Relaxed) {
            anyhow::bail!("writer stopped");
        }
        let (lane_tx, lane_rx) = oneshot::channel();
        let (to, write_lagging) = {
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
            let to = set.head;
            // In-sync first, then the most advanced other copy. Its log is
            // history this writer issued; a source short of `to` makes the job
            // wait for it, then fail. A refused or failed copy's rows do not
            // match its log, so it cannot be a source.
            let source = set
                .copies
                .iter()
                .filter(|(other, copy)| {
                    other.as_str() != node && !copy.catching && !refused_or_failed(&copy.state)
                })
                .max_by_key(|(_, copy)| (copy.state == "in_sync", copy.applied))
                .map(|(other, copy)| (other.clone(), copy.url.clone(), copy.applied));
            let schema = set.schema.clone();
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
            let out = mover.finish(&set_id, &node, to, result).await;
            let _ = done_tx.send(out);
        });
        Ok(Some(done_rx))
    }

    /// The job ended. At `to` the copy is `in_sync` again: every entry after
    /// `to` is already queued behind the job on its lane. On error it stays
    /// `lagging` for the probe. A `refused` or `failed` copy stays as it is:
    /// only `catching` is cleared.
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
                        if refused_or_failed(&copy.state) {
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
        let (source_node, source_url, _) = job
            .source
            .clone()
            .context("no other copy to catch up from")?;
        let source = self
            .cluster
            .conn(&source_node, &source_url)
            .await
            .context("catch-up source")?;
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        let mut waiting_since: Option<Instant> = None;
        let mut snapshotted = false;
        while applied < job.to {
            // Subscribe before the source read so an apply on the source
            // during that read cannot be missed.
            let wait = self.applied.notified();
            tokio::pin!(wait);
            if job.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            let from = applied + 1;
            let end = applied.saturating_add(batch).min(job.to);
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
            let (source_now, _) =
                crate::link::state_of(&source, &self.namespace, &self.database)
                    .await
                    .context("catch-up source state")?;
            if from <= source_now {
                if snapshotted {
                    anyhow::bail!("catch-up source log has no entry {from}, even after a snapshot");
                }
                let (l0, l0_fence) = self.snapshot(job, &source, &source_url, from).await?;
                snapshotted = true;
                applied = l0;
                fence = l0_fence;
                waiting_since = None;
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
        self.cluster.snapshot_hold_point().await;
        let dump = crate::http::export(
            self.cluster.config(),
            source_url,
            &self.namespace,
            &self.database,
        )
        .await
        .context("snapshot export")?;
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
        Ok((l0, l0_fence))
    }
}

fn enter(inflight: &AtomicU32, peak: &AtomicU32) {
    let now = inflight.fetch_add(1, Ordering::Relaxed) + 1;
    peak.fetch_max(now, Ordering::Relaxed);
}

fn leave(inflight: &AtomicU32) {
    inflight.fetch_sub(1, Ordering::Relaxed);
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
    let (y, m, d, hh, mm, ss) = civil(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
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
            occupied: BTreeSet::new(),
            unsettled: BTreeSet::from([lsn]),
            copies: HashMap::new(),
            schema: Vec::new(),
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
            sets.try_lock().unwrap().get("s").unwrap().unsettled.is_empty(),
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
            sets.try_lock().unwrap().get("s").unwrap().unsettled.contains(&1),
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
            assert!(
                Instant::now() < deadline,
                "spawn never cleared unsettled"
            );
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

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

/// How long the fill `resolve_quorum` runs for a copy behind the head may wait
/// for its catch-up job (scale-audit H9Q): half of the 60 s the first write is
/// given once a majority answers again. A few entries take under a second. A
/// snapshot of a large set goes on after this on the copy's lane, and the
/// writes go on as they do after a fill that failed.
const QUORUM_FILL_WAIT: Duration = Duration::from_secs(30);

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

/// Clamp `ack` into `1..=copies.max(1)` so a degenerate row can never ack with
/// zero copies committed or wait for more copies than exist.
fn effective_ack(ack: i32, copies: i32) -> i32 {
    ack.clamp(1, copies.max(1))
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

/// Whether a copy may be part of an ack quorum (D15, review C2): configured,
/// not `joining`, and not on a `removed` node. A `joining` copy has never
/// been written to; a `removed` node never answers again.
fn quorum_member(copy: &store::CopyRow) -> bool {
    copy.state != "joining" && copy.node_state != "removed"
}

/// The answers that end an `ack` > 1 claim (D15, review C2): `majority`
/// member copies that hold a `_repl:state` row, or every member answered
/// empty (a new set, or every copy wiped). An empty copy counts only then:
/// while a member has not answered, it may still hold the acknowledged
/// history that two wiped disks would otherwise outvote. One row-holding
/// copy is not a majority of two: the operator lowers `copies` or restores
/// a copy from a backup.
fn quorum_reached(majority: usize, members: usize, confirmed: &[&Seen]) -> bool {
    let rows = confirmed.iter().filter(|seen| seen.row).count();
    let empty = confirmed.iter().filter(|seen| !seen.row).count();
    rows >= majority || (members > 0 && empty >= members)
}

#[derive(Clone)]
struct Seen {
    node: String,
    url: String,
    /// Database this copy was read from. A rebuild can move it off the set name.
    database: String,
    applied: i64,
    applied_fence: i64,
    pg_state: String,
    /// `false` when the copy has no `_repl:state` row yet (a database that
    /// does not exist reads as position 0; there is nothing to fence).
    /// The fence pass branches on that before building `Seen`; the quorum
    /// counts such a copy only when every member answered empty (D15).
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
    /// A fence higher than this writer's is already stored: that copy and fence.
    Stopped {
        node: String,
        stored: i64,
    },
}

/// A claim met a copy that stores a higher fence than the lease gave it
/// (review L8). The caller raises the lease's fence past `stored` and
/// claims again. The text keeps "fenced" for callers that match on it.
#[derive(Debug)]
pub(crate) struct StoredFence {
    pub(crate) stored: i64,
}

impl std::fmt::Display for StoredFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "fenced: a copy stores fence {}, above this claim's",
            self.stored
        )
    }
}

impl std::error::Error for StoredFence {}

/// The fence a claim met, when it failed on one.
pub(crate) fn stored_fence(err: &anyhow::Error) -> Option<i64> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<StoredFence>())
        .map(|found| found.stored)
}

/// Claims after a restore before the fence passes what the copies store.
pub(crate) const FENCE_CATCH_UP_TRIES: usize = 4;

async fn read_one(
    cluster: &Cluster,
    set_id: &str,
    namespace: &str,
    database: &str,
    node: &str,
    url: &str,
    pg_state: &str,
) -> CopyRead {
    let _ = set_id;
    let conn = match tokio::time::timeout(crate::layout::PROBE_DIAL, cluster.conn(node, url)).await
    {
        Ok(Ok(conn)) => conn,
        // The node did not answer its last dial, within a probe interval: the
        // same pause as a dial that does not return here (scale-audit L8).
        Ok(Err(err)) if crate::link::unanswered(&err) => return CopyRead::Miss(node.to_string()),
        Ok(Err(_)) => return CopyRead::Gone(node.to_string()),
        Err(_) => return CopyRead::Miss(node.to_string()),
    };
    let read = match crate::link::repl_state_row_bounded(
        &conn,
        namespace,
        database,
        crate::layout::PROBE_DIAL,
    )
    .await
    {
        Some(result) => result,
        None => {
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
        database: database.to_string(),
        applied,
        applied_fence,
        pg_state: pg_state.to_string(),
        row,
    };
    match read {
        Ok(Some((applied, applied_fence, fence))) => {
            #[cfg(feature = "fault")]
            let fence = match cluster.peek_fault(&copy_slot(set_id, node)) {
                Some(crate::cluster::Fault::StateFence(forced)) => forced,
                _ => fence,
            };
            CopyRead::Row {
                seen: seen(applied, applied_fence, true),
                fence,
            }
        }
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
/// unseen so its lsn is not reused. A dial the node did not answer within a
/// probe interval is kept as that, and counts as the pause it was (scale-audit
/// L8); a kept refusal is the stopped host.
async fn refused_host(cluster: &Cluster, node: &str, url: &str) -> bool {
    cluster.disconnect(node).await;
    match tokio::time::timeout(crate::layout::PROBE_DIAL, cluster.conn(node, url)).await {
        Ok(Err(err)) => !crate::link::unanswered(&err),
        Ok(Ok(_)) | Err(_) => false,
    }
}

async fn fence_one(
    cluster: &Cluster,
    set_id: &str,
    namespace: &str,
    database: &str,
    writer_fence: i64,
    row: Seen,
) -> FenceCopy {
    let _ = set_id;
    #[cfg(feature = "fault")]
    if cluster.peek_fault(&copy_slot(set_id, &row.node))
        == Some(crate::cluster::Fault::StateMovingLsn)
    {
        return FenceCopy::Moved(row.node);
    }
    let conn =
        match tokio::time::timeout(crate::layout::PROBE_DIAL, cluster.conn(&row.node, &row.url))
            .await
        {
            Ok(Ok(conn)) => conn,
            _ => return FenceCopy::Miss,
        };
    let wrote = crate::link::advance_fence_bounded(
        &conn,
        namespace,
        database,
        writer_fence,
        row.applied,
        crate::layout::PROBE_DIAL,
    )
    .await;
    match wrote {
        Some(Err(err)) if missing_target(&err) => {
            return FenceCopy::Confirmed(Seen {
                row: false,
                applied: 0,
                applied_fence: 0,
                ..row
            });
        }
        Some(Ok(())) => {}
        _ => return FenceCopy::Miss,
    }
    let read = match crate::link::repl_state_row_bounded(
        &conn,
        namespace,
        database,
        crate::layout::PROBE_DIAL,
    )
    .await
    {
        Some(Ok(read)) => read,
        _ => return FenceCopy::Miss,
    };
    let Some((applied, applied_fence, fence)) = read else {
        return FenceCopy::Miss;
    };
    if fence > writer_fence {
        return FenceCopy::Stopped {
            node: row.node,
            stored: fence,
        };
    }
    if applied != row.applied || fence != writer_fence {
        return FenceCopy::Moved(row.node);
    }
    FenceCopy::Confirmed(Seen {
        node: row.node,
        url: row.url,
        database: row.database,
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
    /// Both logs were read but share no row (trimmed past each other).
    /// Neither tail is called extra; the copy behind is caught up or
    /// snapshotted past the log (review M1).
    Disjoint,
    /// A log read failed. Never treated as agreement (review H12).
    Unreadable { candidate_failed: bool },
    /// Fences differ at a shared lsn. `on_candidate` means the candidate is
    /// the longer copy and is not the reference.
    Extra { on_candidate: bool, common: i64 },
}

/// The shorter log is a prefix of the reference over the rows both still hold.
/// Retention keeps the floor row and a refill writes a checkpoint at its
/// alignment lsn, so the overlap starts at the later of the two oldest rows
/// and runs through `tip`. The reference has to hold `tip`: without that row
/// the copy is past the log. Applied 0 has no row to disagree. A hole or a
/// fence mismatch inside the overlap is not a prefix.
#[cfg(test)]
fn same_log_prefix(reference: &BTreeMap<i64, i64>, shorter: &BTreeMap<i64, i64>, tip: i64) -> bool {
    if tip == 0 {
        return true;
    }
    let (Some(at_ref), Some(at_short)) = (reference.get(&tip), shorter.get(&tip)) else {
        return false;
    };
    if at_ref != at_short {
        return false;
    }
    let Some(start_ref) = oldest_upto(reference, tip) else {
        return false;
    };
    let Some(start_short) = oldest_upto(shorter, tip) else {
        return false;
    };
    (start_ref.max(start_short)..=tip).all(|lsn| {
        matches!(
            (reference.get(&lsn), shorter.get(&lsn)),
            (Some(left), Some(right)) if left == right
        )
    })
}

/// Lowest lsn still in `log` at or below `tip`.
#[cfg(test)]
fn oldest_upto(log: &BTreeMap<i64, i64>, tip: i64) -> Option<i64> {
    log.keys().copied().find(|lsn| *lsn <= tip)
}

/// Where two logs part (review M1). Walking down from `tip`: the highest lsn
/// both logs hold under the same fence. Two logs that agree on `(lsn, fence)`
/// agree below it (the guard's `prev_fence` chain), so rows retention already
/// deleted do not matter, as they did when this walked up from lsn 1 and a
/// trimmed log met 0. When they share rows but agree on none, one below the
/// lowest shared lsn: every row either still holds disagrees. `Some(0)` for a
/// `tip` of 0. `None` when the logs share no row at all: nothing is known.
#[cfg(test)]
fn common_point(left: &BTreeMap<i64, i64>, right: &BTreeMap<i64, i64>, tip: i64) -> Option<i64> {
    if tip <= 0 {
        return Some(0);
    }
    let mut lowest_shared = None;
    for (lsn, fence) in left.range(..=tip).rev() {
        match right.get(lsn) {
            Some(other) if other == fence => return Some(*lsn),
            Some(_) => lowest_shared = Some(*lsn),
            None => {}
        }
    }
    lowest_shared.map(|lsn| lsn - 1)
}

/// Highest `(applied_lsn, applied_fence)` in the read set. On a set that is
/// not a shard, a `lagging` copy is left out while enough others answer.
/// On a shard the higher tip is valid history even when Postgres still says
/// `lagging` (recover-5 H3). `refused` and `failed` never win. A `joining`
/// copy never wins and is not "another answer" (D15, review C2): it has
/// never been part of an ack quorum. A copy that holds a `_repl:state` row
/// wins over one that has none, whatever the order of the read set.
fn reference_of(ack: i32, copies: usize, read: &[Seen], shard: bool) -> Option<&Seen> {
    let need = read_set_need(ack, copies);
    let others = read
        .iter()
        .filter(|row| {
            row.pg_state != "lagging"
                && row.pg_state != "joining"
                && !refused_or_failed(&row.pg_state)
        })
        .count();
    let enough = if ack > 1 { others >= need } else { others > 0 };
    read.iter()
        .filter(|row| {
            if refused_or_failed(&row.pg_state) || row.pg_state == "joining" {
                return false;
            }
            shard || !enough || row.pg_state != "lagging"
        })
        .max_by_key(|row| (row.row, row.applied, row.applied_fence))
}

/// Whether a rederive of the head may move it (scale-audit M25). On an
/// `ack` > 1 set it needs what the claim needs: `read_set_need` answers out
/// of the set's `copies`, and under D15 an answer that holds no
/// `_repl:state` row counts only when every member answered empty. `ack` 1
/// needs one answer. A `joining`, `refused` or `failed` copy is no answer:
/// the first was never written to, the other two are about to be repaired,
/// so none of them vouches for the acknowledged history. `members` is how
/// many non-`joining` copies the set has.
fn rederive_has_quorum(ack: i32, copies: usize, members: usize, read: &[Seen]) -> bool {
    let answers: Vec<&Seen> = read
        .iter()
        .filter(|seen| seen.pg_state != "joining" && !refused_or_failed(&seen.pg_state))
        .collect();
    if ack > 1 {
        quorum_reached(read_set_need(ack, copies), members, &answers)
    } else {
        !answers.is_empty()
    }
}

/// On a set that is not a shard, a copy whose log is not a prefix of the
/// highest tip is an extra tail: it does not become the reference, and
/// the reference does not gain its entries. A longer tip that disagrees
/// on a shared fence is the tail. A same-length tip with a lower fence is
/// the tail. A shorter log with the same fences is only behind.
async fn elect_reference<'a>(
    cluster: &Cluster,
    namespace: &str,
    batch: i64,
    ack: i32,
    copies: usize,
    read: &'a [Seen],
    shard: bool,
) -> (Option<&'a Seen>, Vec<(String, i64)>) {
    if shard {
        return (reference_of(ack, copies, read, true), Vec::new());
    }
    let mut banned = HashSet::new();
    let mut extras = Vec::new();
    loop {
        let eligible: Vec<Seen> = read
            .iter()
            .filter(|row| !banned.contains(&row.node))
            .cloned()
            .collect();
        let Some(node) = reference_of(ack, copies, &eligible, false).map(|row| row.node.clone())
        else {
            return (None, extras);
        };
        let candidate = read.iter().find(|row| row.node == node).expect("candidate");
        let mut reject: Option<i64> = None;
        let mut candidate_unreadable = false;
        let mut pending = Vec::new();
        for other in read {
            if other.node == candidate.node
                || banned.contains(&other.node)
                || refused_or_failed(&other.pg_state)
            {
                continue;
            }
            match tail_of(cluster, namespace, batch, candidate, other).await {
                Tail::Agree | Tail::Disjoint => {}
                Tail::Unreadable { candidate_failed } => {
                    if candidate_failed || candidate.applied > other.applied {
                        banned.insert(candidate.node.clone());
                        candidate_unreadable = true;
                        break;
                    }
                }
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
        if candidate_unreadable {
            continue;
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

/// `other` against `candidate`. Checks the single tip row first (under the
/// guard's `prev_fence` chain, matching `(tip, fence)` guarantees matching
/// prefixes below `tip`), and pages downward in `batch` windows only on a
/// mismatch (review H12).
async fn tail_of(
    cluster: &Cluster,
    namespace: &str,
    batch: i64,
    candidate: &Seen,
    other: &Seen,
) -> Tail {
    let tip = candidate.applied.min(other.applied);
    if tip == 0 {
        return Tail::Agree;
    }
    let Ok(left_tip) = fences_range(cluster, namespace, candidate, tip, tip).await else {
        return Tail::Unreadable {
            candidate_failed: true,
        };
    };
    let Ok(right_tip) = fences_range(cluster, namespace, other, tip, tip).await else {
        return Tail::Unreadable {
            candidate_failed: false,
        };
    };
    if let (Some(l), Some(r)) = (left_tip.get(&tip), right_tip.get(&tip)) {
        if l == r {
            return Tail::Agree;
        }
    }
    let mut lowest_shared = if left_tip.contains_key(&tip) && right_tip.contains_key(&tip) {
        Some(tip)
    } else {
        None
    };
    let mut high = tip - 1;
    while high >= 1 {
        let low = (high - batch + 1).max(1);
        let Ok(left) = fences_range(cluster, namespace, candidate, low, high).await else {
            return Tail::Unreadable {
                candidate_failed: true,
            };
        };
        let Ok(right) = fences_range(cluster, namespace, other, low, high).await else {
            return Tail::Unreadable {
                candidate_failed: false,
            };
        };
        for lsn in (low..=high).rev() {
            match (left.get(&lsn), right.get(&lsn)) {
                (Some(l), Some(r)) if l == r => {
                    return Tail::Extra {
                        on_candidate: candidate.applied > other.applied,
                        common: lsn,
                    };
                }
                (Some(_), Some(_)) => lowest_shared = Some(lsn),
                _ => {}
            }
        }
        if left.is_empty() || right.is_empty() {
            break;
        }
        high = low - 1;
    }
    match lowest_shared.map(|lsn| lsn - 1) {
        Some(common) => Tail::Extra {
            on_candidate: candidate.applied > other.applied,
            common,
        },
        None => Tail::Disjoint,
    }
}

/// One range read of `_repl_log` from `from` through `to` on this copy.
async fn fences_range(
    cluster: &Cluster,
    namespace: &str,
    copy: &Seen,
    from: i64,
    to: i64,
) -> anyhow::Result<BTreeMap<i64, i64>> {
    let bound = Duration::from_secs(2);
    let conn = tokio::time::timeout(bound, cluster.maint_conn(&copy.node, &copy.url))
        .await
        .map_err(|_| anyhow::anyhow!("fences_range dial {} timed out", copy.node))??;
    match tokio::time::timeout(
        bound,
        crate::link::log_fences(&conn, namespace, &copy.database, from, to),
    )
    .await
    {
        Ok(Ok(map)) => Ok(map),
        Ok(Err(err)) => {
            cluster.drop_maint_conn(&copy.node, &conn).await;
            Err(err)
        }
        Err(_) => {
            cluster.drop_maint_conn(&copy.node, &conn).await;
            anyhow::bail!("fences_range on {} timed out", copy.node)
        }
    }
}

/// First pause between `settle_short` resend rounds. Doubles up to the probe
/// interval. The first round is sent at once.
const FIRST_RESEND: Duration = Duration::from_millis(50);

/// Maximum `settle_short` resend rounds when no copy has committed the entry
/// (review H2). Each round waits at most the 8 s `LaneCopy::send` timeout, so
/// 3 rounds bounds a job's occupied wait to 24 s (32 s including the initial
/// send) while still riding out a brief transient drop. Safe with C1's body
/// digest: if a copy applied the entry and lost every reply, a later body at
/// that lsn is classified `divergent` rather than silently dropped.
const MAX_UNCOMMITTED_RESENDS: u32 = 3;

fn is_timeout(err: &SendError) -> bool {
    match err {
        SendError::Transport(e) | SendError::Resource(e) => {
            let msg = format!("{e:#}").to_ascii_lowercase();
            msg.contains("timed out") || msg.contains("timeout")
        }
        SendError::Body(_) => false,
    }
}

fn grow_resend_wait(wait: Duration, cap: Duration) -> Duration {
    wait.saturating_mul(2).min(cap)
}

struct CopyRt {
    url: String,
    /// Live database name, shared with the lane. A switch replaces the string
    /// so the next send and the next read follow it.
    database: Arc<std::sync::Mutex<String>>,
    applied: i64,
    state: String,
    /// A catch-up job is on this copy's lane. Live entries are queued behind it,
    /// so the copy is a write target while its stored state is still `lagging`;
    /// at most `lag_entries` of them, past which the copy goes `lagging`
    /// (scale-audit L8: a catch-up hung on its node collects no more).
    catching: bool,
    behind_since: Option<Instant>,
    tx: LaneTx,
    /// Most entries ever in flight at once on this copy's lane.
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    peak: Arc<AtomicU32>,
    /// Last `lsn` this copy still shares with the reference, as the claim or
    /// a catch-up that found it divergent recorded it. A commit-set rebuild
    /// takes its own common point against the copy it exports from
    /// (divergence.md step 4, scale-audit M24).
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    common: Option<i64>,
    /// The lsn this copy's last catch-up job was refused at. A job refused
    /// at the same lsn again makes the copy `refused` (scale-audit M9).
    refused_replay: Option<i64>,
    /// Set by `remove_copy` before the copy leaves the set. The catch-up job
    /// on its lane keeps its own reference and stops at its next batch, as a
    /// stopped writer's job does (scale-audit L16).
    cancelled: Arc<AtomicBool>,
}

impl CopyRt {
    fn db(&self) -> String {
        self.database
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

struct SetRt {
    row: SetRow,
    head: i64,
    head_fence: i64,
    /// Highest `_repl_log` lsn retention has range-deleted. `0` means none.
    trimmed: i64,
    /// Highest `_layout_commit` row retention has deleted (a commit set).
    commit_trimmed: i64,
    /// The log passed `REPL_LOG_ALERT` and the alert was logged; it is logged
    /// again only after the log drops back under the limit (review L2).
    log_alerted: bool,
    /// Lsns that committed on fewer than `ack` copies and are not settled,
    /// each with the digest of the body that occupies it. No new lsn is
    /// issued for this set while any is (recover.md step 3). A shard write
    /// of the very body an occupied lsn holds is the pump re-sending a commit
    /// a settle already resends: that one returns at once (C1).
    occupied: BTreeMap<i64, String>,
    /// Lsns issued and not yet resolved. A successor whose copies answer `gap`
    /// waits while an earlier lsn here may still become a hole (step 4).
    unsettled: BTreeSet<i64>,
    copies: HashMap<String, CopyRt>,
    /// Shard copies that missed the claim. No new lsn is issued until each one
    /// answers or leaves the set: the next entry would reuse a tip still on
    /// that disk (recover-5 H5).
    unseen: HashSet<String>,
    /// When the copies in `unseen` last went unread: the claim, or the last
    /// admit one of them answered (review L9). A copy that has not answered
    /// for `config.down` since stops blocking (review M3, D8).
    unseen_since: Instant,
    /// Owner plus layout DDL. Applied when catch-up replays a wiped copy from 1.
    schema: Vec<String>,
    /// A layout shard. Divergence on a shard stays for step 8.
    shard: bool,
    /// A layout commit set. Its extra tail's tags are reported before the
    /// snapshot removes the database (divergence.md step 4).
    commit: bool,
    /// A rederive of the head reached no copy, so the head may name an lsn no
    /// copy holds (review M4). The next write, `gap`, or catch-up runs it again.
    rederive: bool,
    /// `ack > 1` set whose majority did not answer within `config.down` during
    /// claim (D11, H9). No head is chosen yet; writes gate on completing the
    /// majority read and fence before issuing an lsn.
    quorum_pending: bool,
}

enum Job {
    /// One live entry. Shared with every target copy and the apply task; the
    /// body is never cloned after the lsn is issued.
    Entry {
        entry: Arc<Entry>,
        /// The fence the guard checks. A live entry's own fence. A repair
        /// resend of an entry an earlier writer issued sends this writer's.
        writer_fence: i64,
        /// A resend (the refusal ladder's rounds, a hole, the resend that
        /// confirms a refusal): it wants the copy's real answer, so it dials
        /// even while a dial that did not answer is kept for the node
        /// (scale-audit L8). A first send is answered by that failure.
        resend: bool,
        reply: oneshot::Sender<Result<ApplyReply, SendError>>,
    },
    /// Bring the copy to `to` from another copy's `_repl_log`.
    CatchUp(CatchUp),
}

/// The lane's receiving end is gone: the writer dropped it, or `close_lanes`.
struct LaneClosed;

/// A lane's sending end, with how many jobs stand in its queue unopened by
/// the lane (scale-audit L8). The channel is unbounded, and a lane busy with
/// a catch-up hung on its node would collect every entry issued meanwhile:
/// the writer caps that queue at `lag_entries` by this count.
#[derive(Clone)]
struct LaneTx {
    tx: mpsc::UnboundedSender<Job>,
    queued: Arc<AtomicU64>,
}

impl LaneTx {
    fn new() -> (Self, mpsc::UnboundedReceiver<Job>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                queued: Arc::new(AtomicU64::new(0)),
            },
            rx,
        )
    }

    /// Queue `job`. A lane that closed takes nothing, and counts nothing.
    /// (No `SendError<Job>` back: a `Job` is large, and no caller reads it.)
    fn send(&self, job: Job) -> Result<(), LaneClosed> {
        self.queued.fetch_add(1, Ordering::Relaxed);
        match self.tx.send(job) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.queued.fetch_sub(1, Ordering::Relaxed);
                Err(LaneClosed)
            }
        }
    }

    /// Jobs sent and not yet taken off the queue by the lane.
    fn queued(&self) -> u64 {
        self.queued.load(Ordering::Relaxed)
    }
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
    /// Node, url, applied position, and the database that node serves.
    source: Option<(String, String, i64, String)>,
    /// `repl_set.database`. A rebuild imports into the other name on this node.
    set_database: String,
    /// Lease holder. The switch updates `repl_copy` only while this holder
    /// still owns `writer_fence`.
    holder: String,
    writer_fence: i64,
    /// Snapshot from the reference first. A plain copy with an extra tail is
    /// rebuilt this way; a shard is not (divergence.md step 3).
    rebuild: bool,
    /// The copy's row is `joining`: placement added it (steps 12 and 13), so
    /// an empty one is filled from a snapshot as soon as the source is past 0
    /// (scale-audit D13).
    joining: bool,
    /// A layout shard. A missing source is replayed from the commit set.
    shard: bool,
    /// This set is a layout commit set. The rebuild reports the extra tail.
    commit: bool,
    /// This copy was recorded as a survivor of the restarted history (review
    /// D8, C2). A catch-up that finds data on it keeps it instead.
    survivor: bool,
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
    /// The writer's `down` nodes. The job stops at its next batch once its
    /// node is in it.
    down: Arc<std::sync::Mutex<HashSet<String>>>,
    /// The copy's own cancel flag (`CopyRt::cancelled`): placement removed
    /// the copy while this job was queued or running, so it stops at its next
    /// batch like a stopped one (scale-audit L16).
    cancelled: Arc<AtomicBool>,
    /// Set once a snapshot switched this copy to the database built from the
    /// reference: the divergent database is gone (scale-audit M8).
    switched: Arc<AtomicBool>,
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
    /// The lowest cursor of the layout's shards: `_layout_commit` keeps every
    /// commit after it (review H4, D4). `None` while a shard's cursor is not
    /// known.
    fn commit_floor<'a>(&'a self) -> crate::hooks::BoxFut<'a, Option<i64>>;
}

/// How far `_layout_commit` may be deleted (review H4, D4). It is the shards'
/// queue, so it keeps every commit after the lowest shard cursor (`floor`;
/// unknown keeps everything), unless a retain limit (`limited`) has passed
/// that: then the row goes and that shard is refilled. Never past what every
/// graph copy applied (`graph`), and never at or above a job's pin (`pinned`).
fn layout_commit_through(graph: i64, floor: Option<i64>, limited: i64, pinned: Option<i64>) -> i64 {
    let mut through = floor.unwrap_or(0).max(limited).min(graph);
    if let Some(pinned) = pinned {
        through = through.min(pinned);
    }
    through.max(0)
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
    lease: String,
    holder: String,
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
    /// Repairs a claim queued on a shard set before the layout set `fix`.
    /// Guarded by the `fix` lock, so each is either started or kept, never
    /// dropped. `set_shard_fix` starts them.
    pending_repairs: Arc<std::sync::Mutex<Vec<(String, String, Inherited)>>>,
    /// Copies with a repair loop running, `(set, node)`. A repair asked for
    /// again meanwhile is a no-op (scale-audit M8).
    repairs: Arc<std::sync::Mutex<HashSet<(String, String)>>>,
    /// Log pins of running jobs, by set: `(id, first lsn the job still reads,
    /// when it was taken)`. Retention does not delete at or above a live pin
    /// (review M5, D9).
    pins: Pins,
    next_pin: Arc<AtomicU64>,
    /// Nodes the monitor calls `down`, set by the layout from `repl_node`
    /// (step 11). Their copies get no live entry, a running catch-up job
    /// stops at its next batch, and a job that ends is not `in_sync`
    /// (monitor review M5).
    down: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Per commit set: the copies that may hold the history from before the
    /// set restarted at this claim (review D8, C2). The moment one answers
    /// with data it is `failed`/`survivor`: never a target, a source, or a
    /// rebuild target.
    survivors: Survivors,
}

type Survivors = Arc<std::sync::Mutex<HashMap<String, HashSet<String>>>>;

type Pins = Arc<std::sync::Mutex<HashMap<String, Vec<(u64, i64, Instant)>>>>;

/// While alive, retention keeps every log entry of the set from `from` on:
/// `_repl_log` for a catch-up or a snapshot, `_layout_commit` for a refill or
/// a replay. Dropped when the job ends.
pub(crate) struct LogPin {
    pins: Pins,
    set_id: String,
    id: u64,
}

impl Drop for LogPin {
    fn drop(&mut self) {
        let mut pins = self.pins.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(list) = pins.get_mut(&self.set_id) {
            list.retain(|(id, _, _)| *id != self.id);
            if list.is_empty() {
                pins.remove(&self.set_id);
            }
        }
    }
}

/// A job that has held its pin longer than this is stuck: retention ignores
/// it, so it cannot hold the log forever. Twice `REPL_LOG_RETAIN_SECS`, and
/// never less than ten minutes.
fn pin_age(config: &crate::config::Config) -> Duration {
    (config.log_retain * 2).max(Duration::from_secs(600))
}

/// The lsn retention may delete through, given the job pins on the set: one
/// below the lowest pin that is not older than `max_age`. `None` when no pin
/// holds the set.
fn pinned_limit(pins: &[(u64, i64, Instant)], max_age: Duration) -> Option<i64> {
    pins.iter()
        .filter(|(_, _, since)| since.elapsed() < max_age)
        .map(|(_, from, _)| from - 1)
        .min()
}

pub struct Writer {
    cluster: Cluster,
    lease: String,
    holder: String,
    fence: i64,
    lease_until: Arc<Mutex<Instant>>,
    stopped: Arc<AtomicBool>,
    sets: Sets,
    renew: Option<JoinHandle<()>>,
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    sends: Arc<AtomicU64>,
    lagged_at: Arc<Mutex<HashMap<String, i64>>>,
    owner: Option<Arc<dyn Owner>>,
    mover: Mover,
    /// Commit sets this writer claimed while every copy it read was empty: the
    /// commit history restarted from lsn 0 (review H7).
    restarted: std::sync::Mutex<HashSet<String>>,
    /// Each copy's in-memory position at the last position sweep, keyed by
    /// `(set, node)`. A copy whose position moved since was written; any other
    /// copy is read (step 11).
    swept: std::sync::Mutex<HashMap<(String, String), i64>>,
    /// Occupied-gate waits that actually slept on `Notify`. Fault tests prove
    /// waiters are not polling every 20 ms.
    #[cfg(feature = "fault")]
    gate_waits: Arc<AtomicU64>,
    /// Serialises `resolve_quorum` between background resolution and `write`.
    quorum_lock: Mutex<()>,
}

pub(crate) fn transport(err: &anyhow::Error) -> bool {
    crate::link::transport(err)
}

/// A send that never reached its copy: the dial, the sign-in, the socket
/// gate, or the lane itself did not complete. Nothing was written there, so
/// nothing can land there.
#[derive(Debug)]
struct NotReached;

impl std::fmt::Display for NotReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the copy was not reached")
    }
}

impl std::error::Error for NotReached {}

/// A transport miss that wrote nothing to the copy.
fn unreached(what: impl std::fmt::Display) -> SendError {
    SendError::Transport(anyhow::Error::new(NotReached).context(what.to_string()))
}

/// Whether a failed send may have left the socket: a transport miss that got
/// past the dial, the sign-in, and the gate (a timeout or a reset after the
/// send, a reply dropped after the apply). Only that outcome is unknown.
fn left_the_socket(err: &SendError) -> bool {
    match err {
        SendError::Transport(cause) => !cause
            .chain()
            .any(|cause| cause.downcast_ref::<NotReached>().is_some()),
        _ => false,
    }
}

/// What a write does when no copy confirmed its entry (scale.md, "when a
/// write does not reach ack").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nobody {
    /// Every target rejected the body: it never became history.
    Rejected,
    /// No send left a socket, and no earlier lsn is pending below: no copy
    /// can hold the entry. The head moves back, or is rederived.
    NotSent,
    /// A send left a socket and went unanswered, or every copy is behind an
    /// earlier lsn that is still unsettled: the outcome is unknown. The lsn
    /// stays occupied and the same body is resent until `ack` copies hold it.
    Unknown,
}

/// `refusing`, `resend`, and `gaps` count the replies; `left_socket` counts
/// the misses that may have reached a copy.
fn nobody_committed(
    refusing: usize,
    resend: usize,
    gaps: usize,
    left_socket: usize,
    unsettled_below: bool,
) -> Nobody {
    if refusing > 0 && resend == 0 {
        Nobody::Rejected
    } else if left_socket > 0 {
        Nobody::Unknown
    } else if refusing == 0 && resend > 0 && gaps == resend && unsettled_below {
        // Behind an earlier lsn that is still unsettled: its write fills the gap.
        Nobody::Unknown
    } else {
        Nobody::NotSent
    }
}

/// Every copy this write reached refused the body itself, so it never became
/// history (scale.md, "refused body"). The text is the engine's, on the first
/// copy, and `Display` prints it as the caller read it before the type
/// existed. The caller of a commit set receives the error; a shard's caller
/// parks the commit instead of re-sending it (scale-audit M7, D6).
#[derive(Debug)]
pub(crate) struct BodyRefused {
    text: String,
}

impl std::fmt::Display for BodyRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.text)
    }
}

impl std::error::Error for BodyRefused {}

/// Why every copy refused the body, when that is why `err` failed.
pub(crate) fn body_refused(err: &anyhow::Error) -> Option<String> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<BodyRefused>())
        .map(|refused| refused.text.clone())
}

/// The first copy's refusal, typed when every copy refused the body itself.
fn refused(err: anyhow::Error, every_copy: bool) -> anyhow::Error {
    if every_copy {
        anyhow::Error::new(BodyRefused {
            text: format!("{err:#}"),
        })
    } else {
        err
    }
}

/// `Some(lsn)` when a write returns at once instead of waiting at the
/// occupied gate: a shard set's write whose body is the one an occupied lsn
/// holds. That is the layout's pump re-sending a commit a settle already
/// resends; the pump must not be held, so it gets the error and the commit
/// stays queued (scale.md, write path step 4). Every other body waits for the
/// settle while any lsn is occupied (recover.md step 3), a job's write of the
/// same body included (D1: the caller waits, then gets `Ok`).
fn resent_elsewhere(occupied: &BTreeMap<i64, String>, digest: &str, shard: bool) -> Option<i64> {
    if !shard {
        return None;
    }
    occupied
        .iter()
        .find(|(_, held)| *held == digest)
        .map(|(lsn, _)| *lsn)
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
    /// A dropped writer stops: its renew ends, and the jobs it left running
    /// in the background (fills, repairs) see `stopped` and end too, instead
    /// of holding build slots and retrying for a writer nobody uses.
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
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
        _lease_until: f64,
        owner: Option<Arc<dyn crate::hooks::Owner>>,
    ) -> anyhow::Result<Self> {
        let set = store::load_set(cluster.pool(), set_id).await?;
        let lease = set.lease.clone();
        let sends = Arc::new(AtomicU64::new(0));
        let sets: Sets = Arc::new(Mutex::new(HashMap::new()));
        let lease_until = Arc::new(Mutex::new(Instant::now() + cluster.config().lease));
        let stopped = Arc::new(AtomicBool::new(false));
        let lagged_at = Arc::new(Mutex::new(HashMap::new()));
        let renew = spawn_renew(
            cluster.clone(),
            lease.clone(),
            holder.to_string(),
            fence,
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
            lease: lease.to_string(),
            holder: holder.to_string(),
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
            pending_repairs: Arc::new(std::sync::Mutex::new(Vec::new())),
            repairs: Arc::new(std::sync::Mutex::new(HashSet::new())),
            pins: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_pin: Arc::new(AtomicU64::new(1)),
            down: Arc::new(std::sync::Mutex::new(HashSet::new())),
            survivors: Arc::new(std::sync::Mutex::new(HashMap::new())),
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
            restarted: std::sync::Mutex::new(HashSet::new()),
            swept: std::sync::Mutex::new(HashMap::new()),
            #[cfg(feature = "fault")]
            gate_waits: Arc::new(AtomicU64::new(0)),
            quorum_lock: Mutex::new(()),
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
        let (read, gone, quorum_pending) = if copies.is_empty() {
            (Vec::new(), HashSet::new(), false)
        } else {
            self.fence_read_set(&set, &copies, true).await?
        };
        let shard = crate::layout::is_shard_set(self.cluster.pool(), &set_id).await?;
        let commit = crate::layout::is_commit_set(self.cluster.pool(), &set_id).await?;
        if quorum_pending {
            let mut copy_rt = HashMap::new();
            for copy in &copies {
                let (tx, rx) = LaneTx::new();
                let inflight = Arc::new(AtomicU32::new(0));
                let peak = Arc::new(AtomicU32::new(0));
                let database = Arc::new(std::sync::Mutex::new(copy.database.clone()));
                spawn_lane(
                    self.cluster.clone(),
                    set.namespace.clone(),
                    Arc::clone(&database),
                    copy.node_id.clone(),
                    copy.url.clone(),
                    copy_slot(&set_id, &copy.node_id),
                    rx,
                    Arc::clone(&tx.queued),
                    Arc::clone(&self.sends),
                    inflight,
                    Arc::clone(&peak),
                    Arc::clone(&self.mover.applied),
                );
                copy_rt.insert(
                    copy.node_id.clone(),
                    CopyRt {
                        url: copy.url.clone(),
                        database,
                        applied: copy.applied_lsn,
                        state: copy.state.clone(),
                        catching: false,
                        behind_since: None,
                        tx,
                        peak,
                        common: None,
                        refused_replay: None,
                        cancelled: Arc::new(AtomicBool::new(false)),
                    },
                );
            }
            self.sets.lock().await.insert(
                set_id,
                SetRt {
                    row: set,
                    head: 0,
                    head_fence: 0,
                    trimmed: 0,
                    commit_trimmed: 0,
                    log_alerted: false,
                    occupied: BTreeMap::new(),
                    unsettled: BTreeSet::new(),
                    copies: copy_rt,
                    unseen: HashSet::new(),
                    unseen_since: Instant::now(),
                    schema: Vec::new(),
                    shard,
                    commit,
                    rederive: false,
                    quorum_pending: true,
                },
            );
            return Ok(());
        }
        // The reference is chosen among the set's members (D15, review C2).
        let members = copies.iter().filter(|copy| quorum_member(copy)).count();
        let (reference, extras) = self
            .elect_reference(&set, members.max(1), &read, shard)
            .await;
        let (mut head, mut head_fence) = reference
            .map(|row| (row.applied, row.applied_fence))
            .unwrap_or((0, 0));
        // A copy that missed the claim may already hold the next lsn: on a
        // shard, and on any `ack` 1 set, where one copy is the acknowledgement.
        // It stays unseen until it answers, or until it has been silent for
        // `config.down` while another copy is a target (H5, review M3). A
        // claim that no copy answered leaves every copy unseen: writes wait.
        // A `joining` copy holds no next lsn: it is filled, not admitted.
        let nobody = read.is_empty();
        let unseen = if shard || set.ack <= 1 || nobody {
            copies
                .iter()
                .filter(|copy| {
                    node_live(&copy.node_state)
                        && copy.state != "joining"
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
            let (tx, rx) = LaneTx::new();
            let inflight = Arc::new(AtomicU32::new(0));
            let peak = Arc::new(AtomicU32::new(0));
            let database = Arc::new(std::sync::Mutex::new(copy.database.clone()));
            spawn_lane(
                self.cluster.clone(),
                set.namespace.clone(),
                Arc::clone(&database),
                copy.node_id.clone(),
                copy.url.clone(),
                copy_slot(&set_id, &copy.node_id),
                rx,
                Arc::clone(&tx.queued),
                Arc::clone(&self.sends),
                inflight,
                Arc::clone(&peak),
                Arc::clone(&self.mover.applied),
            );
            copy_rt.insert(
                copy.node_id.clone(),
                CopyRt {
                    url: copy.url.clone(),
                    database,
                    applied,
                    state: copy.state.clone(),
                    catching: false,
                    behind_since: None,
                    tx,
                    peak,
                    common: None,
                    refused_replay: None,
                    cancelled: Arc::new(AtomicBool::new(false)),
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
                commit_trimmed: 0,
                log_alerted: false,
                occupied: BTreeMap::new(),
                unsettled: BTreeSet::new(),
                copies: copy_rt,
                unseen,
                unseen_since: Instant::now(),
                schema: Vec::new(),
                shard,
                commit,
                rederive: false,
                quorum_pending: false,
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
        // A set that is not a shard returns once `ack` copies hold the head
        // (review M6, D10): a divergent copy is snapshotted, and a copy that
        // is behind is caught up, off the claim. A shard's divergent copies
        // are refilled after it already (H1); its fills stay in the claim,
        // because abandoning a dead reference's tip depends on them.
        if !shard {
            let jobs = extras
                .iter()
                .map(|(node, _)| (node.clone(), Inherited::Rebuild))
                .collect();
            self.queue_repairs(&set_id, false, jobs);
        }
        let ack = usize::try_from(set.ack.max(1)).unwrap_or(1);
        let mut at_head = 0_usize;
        for row in &read {
            let state = self
                .copy_state(&set_id, &row.node)
                .await
                .unwrap_or_default();
            if row.applied == head
                && row.applied_fence == head_fence
                && !refused_or_failed(&row.pg_state)
                && !refused_or_failed(&state)
            {
                at_head += 1;
            }
        }
        let mut background: HashSet<String> = HashSet::new();
        let mut fill_failed = false;
        let mut refills = Vec::new();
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
            if !shard && at_head >= ack {
                let from =
                    reference.map(|seen| (seen.node.clone(), seen.url.clone(), seen.applied));
                self.mover.fill_in_background(&set_id, &row.node, from);
                background.insert(row.node.clone());
                continue;
            }
            if shard {
                match self.prefix_of(&set, reference, row).await {
                    // Logs disagree, or the reference no longer holds this tip.
                    // Out of the live stream now; refilled from the commit set
                    // once the claim has returned (H1).
                    Prefix::Divergent => {
                        self.fail_copy(&set_id, &row.node).await;
                        refills.push(row.node.clone());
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
            if self
                .catch_up_copy(&set_id, &row.node, from, None)
                .await
                .is_ok()
            {
                at_head += 1;
            } else {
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
        let mut reference = reference;
        if fill_failed {
            let chosen = reference.map(|row| row.node.clone());
            (head, head_fence) = self
                .abandon_reference(&set_id, &read, chosen.as_deref())
                .await;
            reference = None;
        }
        // The snapshot can be stale by the time the first pass finishes, and a
        // failed fill used to return with that copy still behind. Read the
        // stable read set again and catch up anyone still short of the head (M4).
        // A shard source that stops answering here is abandoned the same way
        // as in the first pass, and the remaining copies are rechecked (M12).
        #[cfg(feature = "fault")]
        self.cluster.recheck_hold_point().await;
        let mut abandoned = 0;
        while let Some(gone) = self
            .recheck_fill(
                &set_id,
                &set,
                &read,
                reference,
                shard,
                head,
                head_fence,
                &mut refills,
                &mut background,
            )
            .await?
        {
            abandoned += 1;
            if abandoned >= read.len() {
                anyhow::bail!("unseen copy");
            }
            (head, head_fence) = self.abandon_reference(&set_id, &read, Some(&gone)).await;
            reference = None;
        }
        // Both databases are gone. The owner restores a commit set; a shard
        // is refilled from that set and does not call the owner (step 8).
        let restarted = commit && !read.is_empty() && read.iter().all(|row| !row.row);
        if restarted {
            self.restarted
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .insert(set_id.clone());
            if let Some(owner) = &self.owner {
                owner.rebuild(&set_id).await?;
            }
            // A copy this claim did not read that Postgres last saw above
            // lsn 0 may still hold the acknowledged history the empty copies
            // know nothing of (review D8, C2). The moment it answers with
            // data it is a survivor: kept, never rebuilt.
            let survivors = copies
                .iter()
                .filter(|copy| {
                    copy.applied_lsn > 0 && !read.iter().any(|row| row.node == copy.node_id)
                })
                .map(|copy| copy.node_id.clone())
                .collect::<Vec<_>>();
            self.mover.remember_survivors(&set_id, survivors);
        }
        // After the fill, so catch-up still reads the log it needs.
        self.mover.retain_scheduled(&set_id).await;
        // A copy a previous writer left `refused`, or `failed` because it was
        // divergent, is repaired now (review M2). `version` and
        // `refused_again` are rebuilt once the copy's version matches an
        // in-sync copy's again (scale-audit M8); `survivor` stays.
        let mut repairs = Vec::new();
        for copy in &copies {
            match (copy.state.as_str(), copy.reason.as_deref()) {
                ("failed", Some("divergent")) if shard => {
                    if !refills.contains(&copy.node_id) {
                        refills.push(copy.node_id.clone());
                    }
                }
                ("failed", Some("divergent")) => {
                    repairs.push((copy.node_id.clone(), Inherited::Rebuild));
                }
                ("refused", _) => repairs.push((copy.node_id.clone(), Inherited::Refused)),
                ("failed", Some("version")) => {
                    repairs.push((copy.node_id.clone(), Inherited::VersionRecheck));
                }
                ("failed", Some("refused_again")) => {
                    repairs.push((copy.node_id.clone(), Inherited::RefusedAgain));
                }
                _ => {}
            }
        }
        // The claim has done its reads. Refill runs after it returns.
        self.queue_shard_refills(&set_id, refills);
        self.queue_repairs(&set_id, shard, repairs);
        Ok(())
    }

    /// One more pass over the read set the fence just confirmed. A copy that is
    /// not `refused` or `failed` and whose live `applied_lsn` is still below
    /// `head` is caught up before the claim returns. A shard whose reference
    /// still answers keeps that head when the copy itself will not take the
    /// fill (N1). A read that does not return is not proof the copy is behind.
    /// On a shard, a source that stops answering is returned instead of an
    /// error: the claim abandons its tip and rechecks from the copies left.
    async fn recheck_fill(
        &self,
        set_id: &str,
        set: &SetRow,
        read: &[Seen],
        reference: Option<&Seen>,
        shard: bool,
        head: i64,
        head_fence: i64,
        refills: &mut Vec<String>,
        background: &mut HashSet<String>,
    ) -> anyhow::Result<Option<String>> {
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
        // The shard source that went quiet, when there is one to abandon.
        let gone = |source: Option<&Seen>| source.map(|seen| seen.node.clone());
        // Copies at the head now. A set that is not a shard fills the rest
        // off the claim once `ack` of them are (review M6).
        let ack = usize::try_from(set.ack.max(1)).unwrap_or(1);
        let mut at_head = 0_usize;
        for row in read {
            if background.contains(&row.node) {
                continue;
            }
            if self
                .live_applied(set_id, set, row)
                .await?
                .is_some_and(|applied| applied >= head)
            {
                at_head += 1;
            }
        }
        for row in read {
            if background.contains(&row.node) {
                continue;
            }
            if !self.needs_fill(set_id, set, row, head).await? {
                continue;
            }
            if !shard && at_head >= ack {
                self.mover
                    .fill_in_background(set_id, &row.node, from.clone());
                background.insert(row.node.clone());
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
                        refills.push(row.node.clone());
                        continue;
                    }
                    Prefix::ReferenceGone => match gone(source) {
                        Some(node) => return Ok(Some(node)),
                        None => anyhow::bail!("unseen copy"),
                    },
                    Prefix::Yes => {}
                }
            }
            if let Err(err) = self
                .catch_up_copy(set_id, &row.node, from.clone(), None)
                .await
            {
                if shard && self.reference_answers(set, source).await {
                    continue;
                }
                if shard {
                    if let Some(node) = gone(source) {
                        return Ok(Some(node));
                    }
                }
                return Err(err);
            }
        }
        for row in read {
            if background.contains(&row.node) {
                continue;
            }
            let Some(applied) = self.live_applied(set_id, set, row).await? else {
                continue;
            };
            if applied >= head {
                continue;
            }
            if shard && self.reference_answers(set, source).await {
                continue;
            }
            if shard {
                if let Some(node) = gone(source) {
                    return Ok(Some(node));
                }
            }
            anyhow::bail!("{} is still behind the head", row.node);
        }
        Ok(None)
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
        // A rebuild during this claim publishes a new database. The position
        // read at the start of the claim still names the previous one.
        let database = self
            .copy_database(set_id, &row.node)
            .await
            .unwrap_or_else(|| row.database.clone());
        let Some(read) = self.state_row(&conn, &set.namespace, &database).await else {
            return Ok(None);
        };
        Ok(state_answer(read).map(|(applied, _, _)| applied))
    }

    /// The copy's live position, for a prefix check against the reference.
    async fn live_seen(&self, set: &SetRow, row: &Seen) -> Option<Seen> {
        let conn = self.dial(&row.node, &row.url).await?;
        let read = self.state_row(&conn, &set.namespace, &row.database).await?;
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
                    // A `joining` copy is filled by catch-up, which makes it
                    // `in_sync`; an empty head is not a fill (D15, review C2).
                    || row.pg_state == "joining"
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
            let _ = store::set_copy_state(
                self.cluster.pool(),
                set_id,
                &node,
                "in_sync",
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
    }

    /// The copy is not a target and not a catch-up source. A shard copy queued
    /// from the claim is refilled once `load_set` returns.
    async fn fail_copy(&self, set_id: &str, node: &str) {
        self.fail_copy_at(set_id, node, None).await;
    }

    /// Leave these shard copies `failed` for the live stream, and refill each
    /// from the commit set without holding the claim.
    /// Before the layout has set its refill hook, the refills are held and
    /// `set_shard_fix` starts them. Without that, a refill that ran first
    /// would find no hook and leave the copy `failed` for good.
    fn queue_shard_refills(&self, set_id: &str, nodes: Vec<String>) {
        let jobs = nodes
            .into_iter()
            .map(|node| (node, Inherited::Refill))
            .collect();
        self.queue_repairs(set_id, true, jobs);
    }

    /// Start repairs off the claim. On a shard set they need the layout's
    /// refill hook, so before it is set they are held for `set_shard_fix`.
    fn queue_repairs(&self, set_id: &str, shard: bool, jobs: Vec<(String, Inherited)>) {
        self.mover.queue_repairs(set_id, shard, jobs);
    }

    /// `failed`, and the common point when this copy's log has an extra tail.
    async fn fail_copy_at(&self, set_id: &str, node: &str, common: Option<i64>) {
        fail_at(
            &self.cluster,
            &self.sets,
            set_id,
            node,
            common,
            store::FailReason::Divergent,
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await;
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
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        elect_reference(
            &self.cluster,
            &set.namespace,
            batch,
            set.ack,
            copies,
            read,
            shard,
        )
        .await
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
            let _ = store::fail_copy(
                self.cluster.pool(),
                set_id,
                &node,
                store::FailReason::Divergent,
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
    }

    /// A shard reference stopped answering during the claim's fill. Its tip is
    /// abandoned: the head moves to the highest copy left that is not
    /// `refused` or `failed`, a copy still above it is `failed`, and the copies
    /// at it are live targets again. Returns the new head.
    async fn abandon_reference(
        &self,
        set_id: &str,
        read: &[Seen],
        abandoned: Option<&str>,
    ) -> (i64, i64) {
        let mut fallback = None;
        for row in read {
            if abandoned == Some(row.node.as_str()) || refused_or_failed(&row.pg_state) {
                continue;
            }
            let state = self.copy_state(set_id, &row.node).await.unwrap_or_default();
            if refused_or_failed(&state) {
                continue;
            }
            if fallback
                .is_none_or(|(applied, fence)| (row.applied, row.applied_fence) > (applied, fence))
            {
                fallback = Some((row.applied, row.applied_fence));
            }
        }
        let (head, head_fence) = fallback.unwrap_or((0, 0));
        {
            let mut sets = self.sets.lock().await;
            if let Some(rt) = sets.get_mut(set_id) {
                rt.head = head;
                rt.head_fence = head_fence;
            }
        }
        if let Some(abandoned) = abandoned {
            self.restore_abandoned(set_id, read, head, head_fence, abandoned)
                .await;
        }
        self.promote_at_head(set_id, read, head, head_fence).await;
        (head, head_fence)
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
            let _ = if state == "failed" {
                store::fail_copy(
                    self.cluster.pool(),
                    set_id,
                    &node,
                    store::FailReason::Divergent,
                    &self.lease,
                    &self.holder,
                    self.fence,
                )
                .await
            } else {
                store::set_copy_state(
                    self.cluster.pool(),
                    set_id,
                    &node,
                    state,
                    &self.lease,
                    &self.holder,
                    self.fence,
                )
                .await
            };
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
        let mut seen = false;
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
            let Some(read) = self
                .state_row(&conn, &row.namespace, &member.database)
                .await
            else {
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
                database: member.database.clone(),
                applied,
                applied_fence,
                pg_state: member.state.clone(),
                row: true,
            });
            seen = true;
        }
        if seen {
            // An unseen copy answered. Should it fall silent again before it
            // leaves `unseen`, its silence counts from this sighting, not from
            // the claim (review L9).
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.unseen_since = Instant::now();
            }
        }
        if !blocked.is_empty() {
            // Silent for `down`, while another copy of the set is a target:
            // its node is down (review M3, D8). It stops blocking, is
            // `lagging`, and is checked for divergence when it returns. With
            // no other target the head is unknown, so writes keep waiting.
            let (down, others) = {
                let sets = self.sets.lock().await;
                match sets.get(set_id) {
                    Some(set) => (
                        set.unseen_since.elapsed() >= self.cluster.config().down,
                        set.copies.iter().any(|(node, copy)| {
                            !set.unseen.contains(node)
                                && !refused_or_failed(&copy.state)
                                && copy.state != "lagging"
                        }) || !answered.is_empty(),
                    ),
                    None => (false, false),
                }
            };
            if down && others {
                for node in &blocked {
                    let applied = self
                        .sets
                        .lock()
                        .await
                        .get(set_id)
                        .and_then(|set| set.copies.get(node))
                        .map(|copy| copy.applied)
                        .unwrap_or(0);
                    let _ = mark_lagging(
                        &self.cluster,
                        &self.sets,
                        &self.lagged_at,
                        set_id,
                        node,
                        applied,
                        &self.lease,
                        &self.holder,
                        self.fence,
                    )
                    .await;
                }
                eprintln!(
                    "surrealastic: {set_id}: {} silent for {:?}, left out",
                    blocked.join(", "),
                    self.cluster.config().down
                );
            } else {
                let mut sets = self.sets.lock().await;
                if let Some(set) = sets.get_mut(set_id) {
                    set.unseen = blocked.into_iter().collect();
                }
                anyhow::bail!("unseen copy");
            }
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
            let Some(read) = self
                .state_row(&conn, &row.namespace, &member.database)
                .await
            else {
                continue;
            };
            let Some((applied, applied_fence, _)) = state_answer(read) else {
                continue;
            };
            answered.push(Seen {
                node: member.node_id.clone(),
                url: url.clone(),
                database: member.database.clone(),
                applied,
                applied_fence,
                pg_state: member.state.clone(),
                row: true,
            });
        }
        // A shard keeps the head the claim chose unless an unseen copy that is
        // ahead has applied a later commit than the copy at that head. Such a
        // copy holds the shard entries of commits the queue no longer covers
        // (it starts after the highest cursor), so it becomes the reference and
        // the path below catches the others up from its log (recover-5 H5).
        // An ahead copy whose cursor is not past the head copy's carries no
        // commit the head copy lacks: the next entry is sent, the guard answers
        // `divergent`, and that copy is refilled from the commit set. A copy at
        // the head under another fence is refilled the same way. A copy that
        // is only behind is caught up.
        let shard = {
            let sets = self.sets.lock().await;
            sets.get(set_id).is_some_and(|set| set.shard)
        };
        let follow_tip = if shard {
            self.ahead_has_later_commit(set_id, &row, &answered).await?
        } else {
            false
        };
        if shard && !follow_tip {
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
                    Prefix::Yes => self.catch_up_copy(set_id, &seen.node, from, None).await?,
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
        // The write proceeds from lsn 0 on copies that hold nothing, without
        // an unseen copy that did not answer: silent, or its node `down` in
        // Postgres by now. Postgres last saw that copy above 0, so it may hold
        // the acknowledged history (review D8, C2): a survivor, kept when it
        // answers with data, never adopted as the head.
        if head == 0 && !answered.is_empty() {
            let commit = self
                .sets
                .lock()
                .await
                .get(set_id)
                .is_some_and(|set| set.commit);
            if commit {
                let survivors = unseen
                    .iter()
                    .filter(|node| {
                        !answered.iter().any(|row| row.node == **node)
                            && members
                                .iter()
                                .any(|copy| copy.node_id == **node && copy.applied_lsn > 0)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                self.mover.remember_survivors(set_id, survivors);
            }
        }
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
                Prefix::Yes => self.catch_up_copy(set_id, &behind.node, from, None).await?,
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

    /// Whether the highest shard copy above the head has applied a later
    /// commit than a copy at the head: its `_layout:cursor` is past that
    /// copy's. `false` when no copy is above the head or none answers at it.
    /// A cursor that cannot be read keeps the copy unseen for this pass.
    async fn ahead_has_later_commit(
        &self,
        set_id: &str,
        row: &SetRow,
        answered: &[Seen],
    ) -> anyhow::Result<bool> {
        let (head, head_fence) = {
            let sets = self.sets.lock().await;
            sets.get(set_id)
                .map(|set| (set.head, set.head_fence))
                .unwrap_or((0, 0))
        };
        let live = |seen: &&Seen| !refused_or_failed(&seen.pg_state);
        let Some(tip) = answered
            .iter()
            .filter(live)
            .filter(|seen| seen.applied > head)
            .max_by_key(|seen| (seen.applied, seen.applied_fence))
        else {
            return Ok(false);
        };
        let Some(at_head) = answered
            .iter()
            .filter(live)
            .find(|seen| seen.applied == head && seen.applied_fence == head_fence)
        else {
            return Ok(false);
        };
        let tip_cursor = self.shard_cursor(row, tip).await?;
        let head_cursor = self.shard_cursor(row, at_head).await?;
        Ok(tip_cursor > head_cursor)
    }

    /// The commit this shard copy's `_layout:cursor` names, 0 when it has none.
    async fn shard_cursor(&self, row: &SetRow, seen: &Seen) -> anyhow::Result<i64> {
        let Some(conn) = self.dial(&seen.node, &seen.url).await else {
            anyhow::bail!("unseen copy");
        };
        let value = match tokio::time::timeout(
            crate::layout::PROBE_DIAL,
            crate::link::query_json(
                &conn,
                &row.namespace,
                &seen.database,
                "SELECT commit FROM _layout:cursor;",
            ),
        )
        .await
        {
            Ok(Ok(value)) => value,
            _ => anyhow::bail!("unseen copy"),
        };
        Ok(crate::layout::json_i64(&value, "commit").unwrap_or(0))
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
        allow_pending: bool,
    ) -> anyhow::Result<(Vec<Seen>, HashSet<String>, bool)> {
        // `ack` > 1: the read must overlap every acked entry, so it needs
        // `copies − ack + 1` answers out of the set's configured copies, not out
        // of the copies on live nodes. With fewer live nodes than that, the
        // `down` ones are read too: the claim waits for a majority instead of
        // choosing a reference without one (step 13).
        //
        // The quorum is formed by the set's members (D15, review C2): a
        // `joining` copy has never been part of an ack quorum, so it is read
        // (it comes back in the read set and is filled from the reference)
        // but counts for nothing. A set whose copies are all `joining` has
        // no member: its copies count as before, so a claim still returns.
        let mut members: Vec<&store::CopyRow> =
            copies.iter().filter(|copy| quorum_member(copy)).collect();
        if members.is_empty() {
            members = copies
                .iter()
                .filter(|copy| copy.node_state != "removed")
                .collect();
        }
        let majority = if set.ack > 1 {
            read_set_need(set.ack, members.len().max(1))
        } else {
            0
        };
        let mut live: Vec<&store::CopyRow> = copies
            .iter()
            .filter(|copy| node_live(&copy.node_state))
            .collect();
        let live_members = live.iter().filter(|copy| quorum_member(copy)).count();
        if set.ack > 1 && live_members < majority {
            live = copies
                .iter()
                .filter(|copy| copy.node_state != "removed")
                .collect();
        }
        if live.is_empty() {
            return Ok((Vec::new(), HashSet::new(), false));
        }
        let mut misses: HashMap<String, u32> = HashMap::new();
        let mut moved_since: HashMap<String, Instant> = HashMap::new();
        let mut moved_out: HashSet<String> = HashSet::new();
        // No copy is left out by the claim on a dial error alone (review M3,
        // D8): a refused connection is a miss like a timeout. A copy that
        // stays silent is unseen, and the write path decides when it is down.
        let gone: HashSet<String> = HashSet::new();
        let mut confirmed: HashMap<String, Seen> = HashMap::new();
        let started = Instant::now();
        let down = self.cluster.config().down;
        // The wait for a majority is the gate's own (D11) and has no bound;
        // past `down` it says once every `down` what it still waits for
        // (scale-audit H9Q).
        let mut noted_at = down;
        let mut reads_every_copy = false;
        loop {
            if self.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            // Only member answers count toward the quorum. An empty member
            // counts once every member answered empty.
            let answers: Vec<&Seen> = members
                .iter()
                .filter_map(|copy| confirmed.get(&copy.node_id))
                .collect();
            let enough = if set.ack > 1 {
                quorum_reached(majority, members.len(), &answers)
            } else {
                false
            };
            let pending: Vec<&store::CopyRow> = live
                .iter()
                .copied()
                .filter(|copy| {
                    !confirmed.contains_key(&copy.node_id)
                        && !gone.contains(&copy.node_id)
                        && !moved_out.contains(&copy.node_id)
                })
                .collect();
            // Every live copy answered and it is still not a quorum (two
            // wiped copies, the survivor on a `down` node): the claim waits,
            // it does not return the empties as the read set.
            if pending.is_empty() && (set.ack <= 1 || enough) {
                return Ok((confirmed_in_order(&live, &confirmed), gone, false));
            }
            let mut to_fence = Vec::new();
            for answer in self.read_copies(set, &pending).await {
                match answer {
                    CopyRead::Gone(node) | CopyRead::Miss(node) => {
                        *misses.entry(node).or_insert(0) += 1;
                    }
                    CopyRead::Empty(seen) => {
                        misses.remove(&seen.node);
                        moved_since.remove(&seen.node);
                        confirmed.insert(seen.node.clone(), seen);
                    }
                    CopyRead::Row { seen, fence } => {
                        misses.remove(&seen.node);
                        if fence > self.fence {
                            self.stopped.store(true, Ordering::Relaxed);
                            if crate::store::checked_fence_raise(self.fence, fence).is_err() {
                                let ceiling = crate::store::fence_ceiling(self.fence);
                                anyhow::bail!(
                                    "fenced: copy {} stores fence {fence}, exceeding ceiling {ceiling} (current {})",
                                    seen.node,
                                    self.fence
                                );
                            }
                            return Err(StoredFence { stored: fence }.into());
                        }
                        if fence == self.fence {
                            moved_since.remove(&seen.node);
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
                        moved_since.remove(&seen.node);
                        confirmed.insert(seen.node.clone(), seen);
                    }
                    FenceCopy::Moved(node) => {
                        misses.remove(&node);
                        let first = *moved_since.entry(node.clone()).or_insert_with(Instant::now);
                        if first.elapsed() >= down {
                            moved_out.insert(node);
                        } else {
                            moved = true;
                        }
                    }
                    // A fence write that does not return is retried. It is not
                    // two state-read misses, so an `ack` 1 claim does not drop
                    // the copy.
                    FenceCopy::Miss => retry = true,
                    FenceCopy::Stopped { node, stored } => {
                        self.stopped.store(true, Ordering::Relaxed);
                        if crate::store::checked_fence_raise(self.fence, stored).is_err() {
                            let ceiling = crate::store::fence_ceiling(self.fence);
                            anyhow::bail!(
                                "fenced: copy {node} stores fence {stored}, exceeding ceiling {ceiling} (current {})",
                                self.fence
                            );
                        }
                        return Err(StoredFence { stored }.into());
                    }
                }
            }
            // An answer, for `ack` > 1: a member that holds a row, the
            // complete all-empty set, or a `joining` copy (a live copy of the
            // set, so the set's nodes are not down). Two empty members are
            // not an answer: the third copy may hold the history they would
            // outvote (D15, review C2). `ack` 1 counts every answer, as before.
            let any_answer = if set.ack > 1 {
                enough
                    || moved
                    || confirmed
                        .values()
                        .any(|seen| seen.row || seen.pg_state == "joining")
            } else {
                !confirmed.is_empty() || moved
            };
            let unreachable = if any_answer {
                live.iter()
                    .filter(|copy| {
                        gone.contains(&copy.node_id)
                            || moved_out.contains(&copy.node_id)
                            || (!confirmed.contains_key(&copy.node_id)
                                && misses.get(&copy.node_id).copied().unwrap_or(0) >= STATE_MISS)
                    })
                    .count()
            } else {
                0
            };
            // `ack` 1 needs every live copy, less the unreachable ones.
            let need = live.len().saturating_sub(unreachable);
            if !moved && !retry && (enough || (set.ack <= 1 && confirmed.len() >= need)) {
                return Ok((confirmed_in_order(&live, &confirmed), gone, false));
            }
            // Nobody answered for `down`: the set's nodes are down (or only
            // empty members answered, leaving a silent survivor). Open anyway,
            // with every copy unseen, so each write waits on its own set
            // instead of the claim waiting for all of them (review M3, D8).
            if !any_answer && !retry && started.elapsed() >= down {
                return Ok((Vec::new(), gone, false));
            }
            // `ack > 1` and a majority did not answer within `down` while at
            // least one populated copy answered: finish the claim with
            // `quorum_pending` so `Layout::open` does not block reads, probes,
            // or other workspaces; writes gate on completing the majority read
            // and fence before issuing an lsn (D11, H9).
            if allow_pending && set.ack > 1 && !enough && !retry && started.elapsed() >= down {
                return Ok((Vec::new(), gone, true));
            }
            // The read set was chosen from the node states the caller loaded
            // once, and a copy on a `down` node is left out while the live
            // members are a majority. Under a wait that choice goes stale: a
            // member still counted live may be the one that never answers
            // (the monitor marks two stopped nodes `down` one after the
            // other), and the node that comes back is the one left out. Once
            // a pass ends and the quorum is still not reached, read every
            // copy that is not `removed`, so a node that comes back is seen
            // (scale-audit H9R). A pass that made the quorum widens nothing:
            // the claim returns on its next pass as before.
            if set.ack > 1 && !reads_every_copy {
                let answered: Vec<&Seen> = members
                    .iter()
                    .filter_map(|copy| confirmed.get(&copy.node_id))
                    .collect();
                if !quorum_reached(majority, members.len(), &answered) {
                    live = copies
                        .iter()
                        .filter(|copy| copy.node_state != "removed")
                        .collect();
                    reads_every_copy = true;
                }
            }
            if started.elapsed() >= noted_at {
                let mut confirmed: Vec<&str> = confirmed.keys().map(String::as_str).collect();
                confirmed.sort_unstable();
                let mut waiting: Vec<&str> =
                    pending.iter().map(|copy| copy.node_id.as_str()).collect();
                waiting.sort_unstable();
                eprintln!(
                    "surrealastic: quorum read {}: {}s without a majority (need {} of {}); confirmed {confirmed:?}, waiting for {waiting:?}, misses {misses:?}, moved out {moved_out:?}, retry {retry}",
                    set.set_id,
                    started.elapsed().as_secs(),
                    majority,
                    members.len()
                );
                noted_at = started.elapsed() + down;
            }
            if !moved {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    pub(crate) async fn is_quorum_pending(&self, set_id: &str) -> bool {
        self.sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| set.quorum_pending)
    }

    /// Complete the majority read, fence, reference election, and initial catch-up
    /// for a set that opened with `quorum_pending` (D11, H9). Blocks until a
    /// majority answers or the writer is stopped.
    pub(crate) async fn resolve_quorum(&self, set_id: &str) -> anyhow::Result<()> {
        let _guard = self.quorum_lock.lock().await;
        let (set, shard) = {
            let sets = self.sets.lock().await;
            let Some(rt) = sets.get(set_id) else {
                anyhow::bail!("set is not on this writer");
            };
            if !rt.quorum_pending {
                return Ok(());
            }
            (rt.row.clone(), rt.shard)
        };
        let copies = store::load_copies(self.cluster.pool(), set_id).await?;
        // The wait for the majority is the gate's own (D11: writes wait while
        // the majority is out) and has no bound; it is said once when it was
        // long, so a hang on this path names its wait (scale-audit H9Q).
        let started = Instant::now();
        let (read, _gone, _) = self.fence_read_set(&set, &copies, false).await?;
        let waited = started.elapsed();
        if waited >= self.cluster.config().down {
            eprintln!(
                "surrealastic: quorum {set_id}: a majority answered {waited:?} into the resolve; electing and filling"
            );
        }
        let members = copies.iter().filter(|copy| quorum_member(copy)).count();
        let (reference, extras) = self
            .elect_reference(&set, members.max(1), &read, shard)
            .await;
        let (head, head_fence) = reference
            .map(|row| (row.applied, row.applied_fence))
            .unwrap_or((0, 0));
        {
            let mut sets = self.sets.lock().await;
            let Some(rt) = sets.get_mut(set_id) else {
                anyhow::bail!("set is not on this writer");
            };
            if !rt.quorum_pending {
                return Ok(());
            }
            rt.head = head;
            rt.head_fence = head_fence;
            for row in &read {
                if let Some(copy) = rt.copies.get_mut(&row.node) {
                    copy.applied = row.applied;
                }
            }
        }
        self.promote_at_head(set_id, &read, head, head_fence).await;
        self.quarantine_divergent_tips(set_id, &read, head, head_fence)
            .await;
        for (node, common) in &extras {
            self.fail_copy_at(set_id, node, Some(*common)).await;
        }
        if !shard {
            let jobs = extras
                .iter()
                .map(|(node, _)| (node.clone(), Inherited::Rebuild))
                .collect();
            self.queue_repairs(set_id, false, jobs);
        }
        let ack = usize::try_from(set.ack.max(1)).unwrap_or(1);
        let mut at_head = 0_usize;
        for row in &read {
            let state = self.copy_state(set_id, &row.node).await.unwrap_or_default();
            if row.applied == head
                && row.applied_fence == head_fence
                && !refused_or_failed(&row.pg_state)
                && !refused_or_failed(&state)
            {
                at_head += 1;
            }
        }
        for row in &read {
            if row.applied >= head || refused_or_failed(&row.pg_state) {
                continue;
            }
            let state = self.copy_state(set_id, &row.node).await.unwrap_or_default();
            if refused_or_failed(&state) {
                continue;
            }
            if !shard && at_head >= ack {
                let from =
                    reference.map(|seen| (seen.node.clone(), seen.url.clone(), seen.applied));
                self.mover.fill_in_background(set_id, &row.node, from);
                continue;
            }
            let from = reference.map(|seen| (seen.node.clone(), seen.url.clone(), seen.applied));
            match self
                .catch_up_copy(set_id, &row.node, from, Some(QUORUM_FILL_WAIT))
                .await
            {
                Ok(()) => at_head += 1,
                Err(err) => {
                    // The fill did not complete: it failed, or it waited out
                    // `QUORUM_FILL_WAIT` for a job that stalls (scale-audit
                    // H9Q). As after a failed fill, the copy stays behind, the
                    // job (if any) stays on its lane, and the set's writes go
                    // on.
                    eprintln!(
                        "surrealastic: quorum {set_id}: the fill of {} did not complete ({err:#}); writes proceed with the copy behind",
                        row.node
                    );
                }
            }
        }
        if let Some(rt) = self.sets.lock().await.get_mut(set_id) {
            rt.quorum_pending = false;
        }
        self.mover.gate.notify_waiters();
        Ok(())
    }

    /// One parallel pass of `_repl:state` reads.
    async fn read_copies(&self, set: &SetRow, copies: &[&store::CopyRow]) -> Vec<CopyRead> {
        let mut pending = FuturesUnordered::new();
        for copy in copies {
            let cluster = self.cluster.clone();
            let set_id = set.set_id.clone();
            let namespace = set.namespace.clone();
            let database = copy.database.clone();
            let node = copy.node_id.clone();
            let url = copy.url.clone();
            let pg_state = copy.state.clone();
            pending.push(async move {
                read_one(
                    &cluster, &set_id, &namespace, &database, &node, &url, &pg_state,
                )
                .await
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
            let set_id = set.set_id.clone();
            let namespace = set.namespace.clone();
            let database = row.database.clone();
            let fence = self.fence;
            pending.push(async move {
                fence_one(&cluster, &set_id, &namespace, &database, fence, row).await
            });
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
    /// probe's connect timeout (counted after the gate, H10): the copy is not
    /// an answer for this pass.
    async fn state_row(
        &self,
        conn: &crate::link::Conn,
        namespace: &str,
        database: &str,
    ) -> Option<anyhow::Result<Option<(i64, i64, i64)>>> {
        crate::link::repl_state_row_bounded(conn, namespace, database, crate::layout::PROBE_DIAL)
            .await
    }

    /// A shard copy is only behind when every lsn it holds carries the same
    /// fence on the reference. One matching tip is not enough (recover-5 M1).
    /// Checks the tip row first, then pages downward in `catchup_batch` windows
    /// until the overlap ends (review H12). A missing row inside the overlap or
    /// a different fence is divergence (step 8). A reference that cannot be
    /// read is not "not a prefix": the claim falls back instead of keeping a
    /// head it cannot serve (recover-5 N4). A shorter copy that cannot be read
    /// is not a prefix either.
    async fn prefix_of(&self, set: &SetRow, reference: Option<&Seen>, behind: &Seen) -> Prefix {
        let tip = behind.applied;
        if tip == 0 {
            return Prefix::Yes;
        }
        let Some(reference) = reference else {
            return Prefix::ReferenceGone;
        };
        let Ok(reference_tip) = self.fences_range(set, reference, tip, tip).await else {
            return Prefix::ReferenceGone;
        };
        let Ok(shorter_tip) = self.fences_range(set, behind, tip, tip).await else {
            return Prefix::Divergent;
        };
        match (reference_tip.get(&tip), shorter_tip.get(&tip)) {
            (Some(at_ref), Some(at_short)) if at_ref == at_short => {}
            _ => return Prefix::Divergent,
        }
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        let mut high = tip - 1;
        while high >= 1 {
            let low = (high - batch + 1).max(1);
            let Ok(reference_page) = self.fences_range(set, reference, low, high).await else {
                return Prefix::ReferenceGone;
            };
            let Ok(shorter_page) = self.fences_range(set, behind, low, high).await else {
                return Prefix::Divergent;
            };
            if reference_page.is_empty() || shorter_page.is_empty() {
                return Prefix::Yes;
            }
            for lsn in (low..=high).rev() {
                match (reference_page.get(&lsn), shorter_page.get(&lsn)) {
                    (Some(l), Some(r)) if l == r => {}
                    (Some(_), Some(_)) => return Prefix::Divergent,
                    (None, _) if reference_page.range(..lsn).next().is_some() => {
                        return Prefix::Divergent;
                    }
                    (_, None) if shorter_page.range(..lsn).next().is_some() => {
                        return Prefix::Divergent;
                    }
                    _ => return Prefix::Yes,
                }
            }
            high = low - 1;
        }
        Prefix::Yes
    }

    /// One range read of `_repl_log` from `from` through `to` on this copy.
    async fn fences_range(
        &self,
        set: &SetRow,
        copy: &Seen,
        from: i64,
        to: i64,
    ) -> anyhow::Result<BTreeMap<i64, i64>> {
        fences_range(&self.cluster, &set.namespace, copy, from, to).await
    }

    /// One state read on the reference after a failed shard fill. The
    /// reference going quiet is what abandons its tip; when it still answers,
    /// the copy being filled was the problem and the head stays (recover-5 N1).
    async fn answers(&self, set: &SetRow, row: &Seen) -> bool {
        let bound = Duration::from_secs(2);
        let Ok(Ok(conn)) =
            tokio::time::timeout(bound, self.cluster.maint_conn(&row.node, &row.url)).await
        else {
            return false;
        };
        match tokio::time::timeout(
            bound,
            crate::link::repl_state_row(&conn, &set.namespace, &row.database),
        )
        .await
        {
            Ok(res) => state_answer(res).is_some(),
            Err(_) => {
                self.cluster.drop_maint_conn(&row.node, &conn).await;
                false
            }
        }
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
            other.as_str() != node
                && !copy.catching
                && !refused_or_failed(&copy.state)
                && copy.state != "joining"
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

    /// Position sweep (step 11): store each copy's `applied_lsn` in
    /// `repl_copy` when it changed. A copy written since the last sweep stores
    /// the position its replies gave. A copy that was not is read from its own
    /// `_repl:state`; one that does not answer is left. Returns the rows written.
    pub async fn sweep_positions(&self) -> anyhow::Result<usize> {
        self.sweep_positions_except(&HashSet::new()).await
    }

    /// The sweep, leaving out copies on `skip` nodes (the monitor's `down`
    /// nodes: a read there only waits out its bound). Every read runs at
    /// once, so one silent copy costs one read bound, not one per copy (step
    /// 11 review, issue 3).
    pub(crate) async fn sweep_positions_except(
        &self,
        skip: &HashSet<String>,
    ) -> anyhow::Result<usize> {
        struct Spot {
            set_id: String,
            node: String,
            url: String,
            namespace: String,
            database: String,
            applied: i64,
            written: bool,
        }
        let spots: Vec<Spot> = {
            let sets = self.sets.lock().await;
            let mut swept = self.swept.lock().unwrap_or_else(|err| err.into_inner());
            // Only this sweep's copies are kept: a set this writer no longer
            // holds (an old epoch) or a copy that moved does not stay (L2). A
            // skipped copy is read, not trusted, when its node returns.
            let last = std::mem::take(&mut *swept);
            let mut spots = Vec::new();
            for (set_id, set) in sets.iter() {
                for (node, copy) in &set.copies {
                    if skip.contains(node) {
                        continue;
                    }
                    let key = (set_id.clone(), node.clone());
                    let before = last.get(&key).copied();
                    swept.insert(key, copy.applied);
                    spots.push(Spot {
                        set_id: set_id.clone(),
                        node: node.clone(),
                        url: copy.url.clone(),
                        namespace: set.row.namespace.clone(),
                        database: copy.db(),
                        applied: copy.applied,
                        written: before.is_some_and(|seen| seen != copy.applied),
                    });
                }
            }
            spots
        };
        let reads = spots.iter().map(|spot| async move {
            if spot.written {
                return Some(spot.applied);
            }
            self.cluster
                .maint_json(
                    &spot.node,
                    &spot.url,
                    &spot.namespace,
                    &spot.database,
                    "SELECT VALUE applied_lsn FROM _repl:state;",
                )
                .await
                .ok()
                .map(|value| first_lsn(&value).unwrap_or(0))
        });
        let positions = futures_util::future::join_all(reads).await;
        let mut stored: HashMap<String, HashMap<String, i64>> = HashMap::new();
        let mut batched: std::collections::BTreeMap<String, Vec<(String, i64)>> =
            std::collections::BTreeMap::new();
        for (spot, position) in spots.iter().zip(positions) {
            let Some(position) = position else {
                continue;
            };
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            if !stored.contains_key(&spot.set_id) {
                let rows = store::load_copies(self.cluster.pool(), &spot.set_id)
                    .await?
                    .into_iter()
                    .map(|row| (row.node_id, row.applied_lsn))
                    .collect();
                stored.insert(spot.set_id.clone(), rows);
            }
            if stored[&spot.set_id].get(&spot.node) == Some(&position) {
                continue;
            }
            batched
                .entry(spot.set_id.clone())
                .or_default()
                .push((spot.node.clone(), position));
        }
        let mut written = 0;
        for (set_id, updates) in batched {
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            written += store::set_copy_positions(
                self.cluster.pool(),
                &set_id,
                &updates,
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await?;
        }
        Ok(written)
    }

    /// Test hook: copies the position sweep remembers.
    #[cfg(feature = "fault")]
    pub fn swept_copies(&self) -> usize {
        self.swept
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len()
    }

    /// Place a new copy of `set_id` on `node` (step 12). Its `repl_copy` row is
    /// already `joining`. It gets a lane and stays out of the live stream
    /// until a catch-up (snapshot or replay from an in-sync copy) brings it to
    /// the head; `finish` then makes it `in_sync`.
    pub(crate) async fn add_copy(&self, set_id: &str, node: &str, url: &str) -> anyhow::Result<()> {
        let mut sets = self.sets.lock().await;
        let set = sets.get_mut(set_id).context("set is not on this writer")?;
        if set.copies.contains_key(node) {
            return Ok(());
        }
        let (tx, rx) = LaneTx::new();
        let peak = Arc::new(AtomicU32::new(0));
        let database = Arc::new(std::sync::Mutex::new(set.row.database.clone()));
        spawn_lane(
            self.cluster.clone(),
            set.row.namespace.clone(),
            Arc::clone(&database),
            node.to_string(),
            url.to_string(),
            copy_slot(set_id, node),
            rx,
            Arc::clone(&tx.queued),
            Arc::clone(&self.sends),
            Arc::new(AtomicU32::new(0)),
            Arc::clone(&peak),
            Arc::clone(&self.mover.applied),
        );
        set.copies.insert(
            node.to_string(),
            CopyRt {
                url: url.to_string(),
                database,
                applied: 0,
                state: "joining".to_string(),
                catching: false,
                behind_since: None,
                tx,
                peak,
                common: None,
                refused_replay: None,
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        );
        Ok(())
    }

    /// Take a set's `copies` and `ack` from `repl_set` as it is now. Placement
    /// calls this each pass: a graph set raised from 1 copy to 3 takes the new
    /// `copies` at once, and `ack` 2 from the pass that promotes it, once two
    /// of its copies are `in_sync` (step 13, scale-audit D14), not the `ack`
    /// it had at claim.
    pub(crate) async fn refresh_policy(&self, row: &SetRow) {
        if let Err(err) = store::validate_set(row) {
            eprintln!("surrealastic: ignoring invalid policy update: {err:#}");
            return;
        }
        let mut sets = self.sets.lock().await;
        if let Some(set) = sets.get_mut(&row.set_id) {
            if set.row.copies != row.copies || set.row.ack != row.ack {
                eprintln!(
                    "surrealastic: {}: copies {} -> {}, ack {} -> {}",
                    row.set_id, set.row.copies, row.copies, set.row.ack, row.ack
                );
                set.row.copies = row.copies;
                set.row.ack = row.ack;
            }
        }
    }

    /// Forget a copy that placement removed (step 12). Its lane ends when the
    /// sender drops. The caller removes the row and the database. A catch-up
    /// job on the lane stops at its next batch (scale-audit L16).
    pub(crate) async fn remove_copy(&self, set_id: &str, node: &str) {
        let mut sets = self.sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            if let Some(copy) = set.copies.remove(node) {
                copy.cancelled.store(true, Ordering::Relaxed);
            }
            set.unseen.remove(node);
        }
        drop(sets);
        self.mover
            .backoff
            .lock()
            .await
            .remove(&(set_id.to_string(), node.to_string()));
    }

    /// Test hook: forget a copy as `remove_copy` does once placement removed
    /// its row. Its lane ends after the job it is running.
    #[cfg(feature = "fault")]
    pub async fn force_removed(&self, set_id: &str, node: &str) {
        self.remove_copy(set_id, node).await;
    }

    /// Nodes the monitor calls `down` now. Replaces the previous set.
    pub(crate) fn set_down_nodes(&self, nodes: HashSet<String>) {
        *self
            .mover
            .down
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = nodes;
    }

    pub async fn force_lagging(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        self.mark_lagging(set_id, node, 0).await
    }

    /// Delete applied log entries, and anything past the retain limits.
    /// One range delete per copy that answers. Tests call this directly.
    pub async fn retain(&self, set_id: &str) -> anyhow::Result<()> {
        self.mover.retain(set_id).await
    }

    /// The wait of `catch_up_copy`: the job it started (`done`), or, when a
    /// job was already on the lane, until the copy is no longer catching.
    async fn wait_for_catch_up(
        &self,
        set_id: &str,
        node: &str,
        done: Option<oneshot::Receiver<anyhow::Result<()>>>,
    ) -> anyhow::Result<()> {
        match done {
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
    /// Catch up every copy of `set_id` that is not in sync and has no catch-up
    /// running, and wait for them. An explicit request: the caller knows a
    /// copy may answer again. A copy that still cannot catch up stays `lagging`.
    pub async fn catch_up(&self, set_id: &str) -> anyhow::Result<()> {
        self.mover.rederive_if_pending(set_id).await;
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
            if let Err(err) = self.catch_up_copy(set_id, &node, None, None).await {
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
    /// its own source, which a later gap does (M2). `bound` ends the wait with
    /// an error and a line naming the job it waited for; the quorum fill passes
    /// one (scale-audit H9Q), every other caller waits as long as the job runs.
    pub(crate) async fn catch_up_copy(
        &self,
        set_id: &str,
        node: &str,
        from: Option<(String, String, i64)>,
        bound: Option<Duration>,
    ) -> anyhow::Result<()> {
        let (waited_for, done) = match self.mover.start(set_id, node, from).await? {
            Some(done) => ("its catch-up job", Some(done)),
            None => ("the catch-up job already on its lane", None),
        };
        let wait = self.wait_for_catch_up(set_id, node, done);
        match bound {
            None => wait.await,
            Some(bound) => match tokio::time::timeout(bound, wait).await {
                Ok(out) => out,
                Err(_) => {
                    eprintln!(
                        "surrealastic: quorum fill {set_id} {node}: waited {bound:?} for {waited_for}"
                    );
                    Err(anyhow::anyhow!(
                        "quorum fill {set_id} {node}: waited {bound:?} for {waited_for}"
                    ))
                }
            },
        }
    }

    /// Queue a catch-up job and return without waiting. The probe uses this so
    /// one long catch-up does not delay the next set. `Ok` when a job is on
    /// the lane or one is already running.
    pub(crate) async fn start_catch_up(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let _ = self.mover.start(set_id, node, None).await?;
        Ok(())
    }

    /// Repair a copy that is `failed` as `divergent` (a snapshot, a refill for
    /// a shard): the probe re-triggers it once its backoff ended (scale-audit
    /// M8). One repair loop runs per copy.
    pub(crate) async fn repair_divergent(&self, set_id: &str, node: &str) {
        let shard = self
            .sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| set.shard);
        let kind = if shard {
            Inherited::Refill
        } else {
            Inherited::Rebuild
        };
        spawn_repair(
            self.mover.clone(),
            set_id.to_string(),
            node.to_string(),
            kind,
        );
    }

    /// A copy `failed` as `refused_again` that placement treats as absent but
    /// has no other node to place a copy on: rebuilt in place, once its
    /// version matches an in-sync copy's again (scale-audit M8). Once per call.
    pub(crate) fn repair_refused_again(&self, set_id: &str, node: &str) {
        spawn_repair(
            self.mover.clone(),
            set_id.to_string(),
            node.to_string(),
            Inherited::RefusedAgain,
        );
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

    pub(crate) fn holder(&self) -> &str {
        &self.holder
    }

    pub(crate) fn lease_name(&self) -> &str {
        &self.lease
    }

    /// Copies of `set_id` that are `in_sync`, not being caught up, and at the
    /// head this writer issued, as `(node, url, database)` in node order: the
    /// copies a refill or a replay of a commit set may read (review H5).
    pub(crate) async fn copies_at_head(&self, set_id: &str) -> Vec<(String, String, String)> {
        let sets = self.sets.lock().await;
        let Some(set) = sets.get(set_id) else {
            return Vec::new();
        };
        let mut out: Vec<(String, String, String)> = set
            .copies
            .iter()
            .filter(|(_, copy)| {
                copy.state == "in_sync" && !copy.catching && copy.applied >= set.head
            })
            .map(|(node, copy)| (node.clone(), copy.url.clone(), copy.db()))
            .collect();
        out.sort_by(|a, b| {
            store::cmp_node_id(&a.0, &b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        out
    }

    /// The row check of review L3 on `set_id`, and a version recheck of each
    /// copy `failed` for another version. Returns the copies whose rows
    /// differed.
    pub async fn verify_rows(&self, set_id: &str) -> anyhow::Result<Vec<String>> {
        for copy in store::load_copies(self.cluster.pool(), set_id).await? {
            if copy.state == "failed" && copy.reason.as_deref() == Some("version") {
                if let Err(err) = self.mover.recheck_version(set_id, &copy.node_id).await {
                    eprintln!(
                        "surrealastic: version recheck {set_id} {}: {err:#}",
                        copy.node_id
                    );
                }
            }
        }
        self.mover.verify_rows(set_id).await
    }

    /// Keep `set_id`'s log (and `_layout_commit`) from `from` on until the
    /// pin drops (review M5).
    pub(crate) fn pin_log(&self, set_id: &str, from: i64) -> LogPin {
        self.mover.pin(set_id, from)
    }

    /// This claim found every copy of commit set `set_id` it read empty: its
    /// history restarted from lsn 0, and shard cursors from before name
    /// commits it no longer has (review H7).
    pub(crate) fn restarted(&self, set_id: &str) -> bool {
        self.restarted
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .contains(set_id)
    }

    /// Database this copy's lane is writing. `None` when the set is not loaded.
    pub(crate) async fn copy_database(&self, set_id: &str, node: &str) -> Option<String> {
        let sets = self.sets.lock().await;
        Some(sets.get(set_id)?.copies.get(node)?.db())
    }

    /// The lane and later reads follow `database` after a fenced switch.
    pub(crate) async fn retarget(&self, set_id: &str, node: &str, database: &str) {
        let sets = self.sets.lock().await;
        if let Some(copy) = sets.get(set_id).and_then(|set| set.copies.get(node)) {
            *copy.database.lock().unwrap_or_else(|err| err.into_inner()) = database.to_string();
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub(crate) fn stopped_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stopped)
    }

    pub fn set_owner(&mut self, owner: Arc<dyn Owner>) {
        self.mover.owner = Some(Arc::clone(&owner));
        self.owner = Some(owner);
    }

    /// Refills a claim queued before this call start now (they were held,
    /// not dropped: `Layout::open` attaches its shard sets first).
    pub(crate) fn set_shard_fix(&self, fix: std::sync::Weak<dyn ShardFix>) {
        let pending = {
            let mut slot = self.mover.fix.lock().unwrap_or_else(|err| err.into_inner());
            *slot = Some(fix);
            std::mem::take(
                &mut *self
                    .mover
                    .pending_repairs
                    .lock()
                    .unwrap_or_else(|err| err.into_inner()),
            )
        };
        for (set_id, node, kind) in pending {
            spawn_repair(self.mover.clone(), set_id, node, kind);
        }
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
    /// `_layout_commit` rows retention has deleted on this commit set (H4).
    pub(crate) async fn commit_trimmed_to(&self, set_id: &str) -> i64 {
        self.sets
            .lock()
            .await
            .get(set_id)
            .map(|set| set.commit_trimmed)
            .unwrap_or(0)
    }

    /// The refilled copy is a live target at `applied`. The stored row is set
    /// by the layout; this only moves the writer's memory. A copy whose
    /// `applied` is below the head (entries issued while it was built) is
    /// `lagging`, not `in_sync`, and `true` is returned: the caller starts its
    /// catch-up from the other copy's log (review H6).
    pub(crate) async fn align_copy(
        &self,
        set_id: &str,
        node: &str,
        applied: i64,
        fence: i64,
    ) -> bool {
        let behind = {
            let mut sets = self.sets.lock().await;
            let Some(set) = sets.get_mut(set_id) else {
                return false;
            };
            if applied >= set.head {
                set.head = applied;
                set.head_fence = fence;
            }
            let behind = applied < set.head;
            if let Some(copy) = set.copies.get_mut(node) {
                copy.applied = applied;
                copy.state = "in_sync".to_string();
                copy.catching = false;
                copy.behind_since = None;
            }
            behind
        };
        if behind {
            let _ = self.mark_lagging(set_id, node, applied).await;
        } else {
            let _ = store::set_copy_state(
                self.cluster.pool(),
                set_id,
                node,
                "in_sync",
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
        behind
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
    /// `None` when the lease is lost: the writer stops. An error is a failed
    /// renew, not a lost lease: the writer keeps going and renews again.
    pub async fn renew(&self) -> anyhow::Result<Option<i64>> {
        match renew_lease(
            &self.cluster,
            &self.lease,
            &self.holder,
            self.fence,
            &self.lease_until,
        )
        .await?
        {
            true => Ok(Some(self.fence)),
            false => {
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
    pub fn rejected_replays(&self) -> u64 {
        self.mover.rejected.load(Ordering::Relaxed)
    }

    /// Test hook: mark a copy `refused` with no occupied lsn, so later writes skip it.
    #[cfg(feature = "fault")]
    pub async fn force_refused(&self, set_id: &str, node: &str) {
        self.mover.mark_refused(set_id, node).await;
    }

    /// `parked` on every copy of `set_id`, or off again: a shard parked, or
    /// landed again, a body every copy refused (scale-audit M7, D6). How many
    /// rows changed; 0 when this writer no longer holds the lease.
    pub(crate) async fn park_set(&self, set_id: &str, parked: bool) -> anyhow::Result<usize> {
        store::park_set(
            self.cluster.pool(),
            set_id,
            parked,
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await
    }

    /// Test hook: drop every copy's lane so the next send gets `lane closed`.
    #[cfg(feature = "fault")]
    pub async fn close_lanes(&self, set_id: &str) {
        let mut sets = self.sets.lock().await;
        let Some(set) = sets.get_mut(set_id) else {
            return;
        };
        for copy in set.copies.values_mut() {
            let (tx, rx) = LaneTx::new();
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
        for (node, copy) in &mut set.copies {
            let (tx, rx) = LaneTx::new();
            spawn_lane(
                self.cluster.clone(),
                namespace.clone(),
                Arc::clone(&copy.database),
                node.clone(),
                copy.url.clone(),
                copy_slot(set_id, node),
                rx,
                Arc::clone(&tx.queued),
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

    /// Test hook: the nodes this writer treats as `down`, as the layout's
    /// probe hands them (`set_down_nodes`): their copies get no live entry
    /// and are no rebuild source (scale-audit M24).
    #[cfg(feature = "fault")]
    pub fn force_down(&self, nodes: &[&str]) {
        self.set_down_nodes(nodes.iter().map(|node| node.to_string()).collect());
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
        // The body rule runs here, once per entry: every copy's send asks the
        // same body again and gets the cached verdict (scale-audit M13).
        body.check()?;
        if self.stopped.load(Ordering::Relaxed) {
            anyhow::bail!("writer stopped");
        }
        if Instant::now() >= *self.lease_until.lock().await {
            anyhow::bail!("lease expired");
        }
        self.mover.rederive_if_pending(set_id).await;

        let mut pending = Some(Entry {
            lsn: 0,
            prev: 0,
            prev_fence: 0,
            fence: self.fence,
            tag: tag.to_string(),
            at: iso_now(),
            body,
        });
        let digest = pending.as_ref().expect("issued once").body.digest();
        // The gate and the issue share one lock: a waiter never sees a free
        // gate then fails because another write occupied it. The lsn is queued
        // on every target lane under that lock, so lanes receive entries in
        // lsn order, and a catch-up job queued under the same lock is either
        // before or after this entry. `Unsettle` is created before any send,
        // so a closed lane cannot leave the lsn in `unsettled`.
        let (entry, waits, lags, ack, unsettle, closed, behind) = loop {
            if self.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            // `ack > 1` set that opened without a majority waits here before
            // issuing an lsn (D11, H9).
            if self.is_quorum_pending(set_id).await {
                self.resolve_quorum(set_id).await?;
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
            if set.quorum_pending {
                drop(sets);
                continue;
            }
            if !set.unseen.is_empty() {
                drop(sets);
                anyhow::bail!("unseen copy");
            }
            if let Some(lsn) = resent_elsewhere(&set.occupied, &digest, set.shard) {
                drop(sets);
                anyhow::bail!(
                    "lsn {lsn} with this body is still unsettled; it is resent until ack"
                );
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
            let ack = effective_ack(set.row.ack, set.row.copies);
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
            let mut behind_on_purpose = HashSet::new();
            let down = self
                .mover
                .down
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clone();
            for (node, copy) in set.copies.iter_mut() {
                if down.contains(node) {
                    // The monitor calls this node `down`: nothing is sent
                    // there, even behind a running catch-up (review M5).
                    continue;
                }
                if copy.catching {
                    // Behind on purpose: its catch-up is ahead of this entry
                    // on the lane. The lag limit does not apply, and a late
                    // `divergent` for this entry is for that catch-up to judge.
                    // The queue behind the catch-up is capped at the lag limit
                    // all the same: a catch-up hung on its node (a black-holed
                    // address, a pause) would collect every entry issued
                    // meanwhile. Past the cap the copy is `lagging`, caught up
                    // later (scale-audit L8).
                    if copy.tx.queued() >= lag_entries {
                        copy.state = "lagging".to_string();
                        lags.push(node.clone());
                        continue;
                    }
                    targets.push((node.clone(), copy.tx.clone()));
                    behind_on_purpose.insert(node.clone());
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
            let mut closed = Vec::new();
            for (node, lane) in targets {
                let (reply_tx, reply_rx) = oneshot::channel();
                if lane
                    .send(Job::Entry {
                        entry: Arc::clone(&entry),
                        writer_fence: entry.fence,
                        resend: false,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    if waits.is_empty() {
                        // No lane took the entry, so nothing can land: the
                        // lsn is free again.
                        if set.head == entry.lsn {
                            set.head = entry.prev;
                            set.head_fence = entry.prev_fence;
                        }
                        drop(sets);
                        drop(unsettle);
                        anyhow::bail!("lane closed");
                    }
                    // A lane closed after an earlier one took the entry. That
                    // copy was not reached; the head stays over the entry the
                    // earlier lane holds.
                    closed.push(node);
                    continue;
                }
                waits.push((node, reply_rx));
            }
            break (entry, waits, lags, ack, unsettle, closed, behind_on_purpose);
        };
        // The entry is issued: a lagging copy's state row that Postgres
        // refuses is logged, not returned. An error here dropped `unsettle`
        // and re-ran the job at a new lsn while a copy could still commit the
        // first body (review L9, C1). As the resend branch below.
        for node in &lags {
            if let Err(mark_err) = self.mark_lagging(set_id, node, entry.lsn).await {
                eprintln!(
                    "surrealastic: mark_lagging {set_id} {node} lsn {}: {mark_err:#}",
                    entry.lsn
                );
            }
        }

        let mut pending = waits.len();
        let mut committed: Vec<String> = Vec::new();
        let mut resend: Vec<String> = Vec::new();
        let mut gaps = 0_usize;
        // Misses that may have reached a copy: only those make the outcome
        // unknown.
        let mut left_socket = 0_usize;
        let mut refusing: Vec<(String, anyhow::Error)> = Vec::new();
        let mut fenced = false;
        // A lane that closed after an earlier one took the entry: that copy
        // was not reached. It is `lagging` and is caught up later.
        for node in closed {
            if let Err(mark_err) = self.mark_lagging(set_id, &node, entry.lsn).await {
                eprintln!(
                    "surrealastic: mark_lagging {set_id} {node} lsn {}: {mark_err:#}",
                    entry.lsn
                );
            }
            resend.push(node);
        }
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
                                if left_the_socket(err) {
                                    left_socket += 1;
                                }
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
            // The same boundary: the head does not move back over an entry a
            // copy may still hold.
            if committed.is_empty() && left_socket == 0 {
                self.rollback_head(set_id, entry.as_ref()).await;
            }
            anyhow::bail!("fenced");
        }
        if committed.len() >= ack as usize {
            // Another copy committed: a copy that rejected this body does not
            // hold the state its log claims.
            for (node, _) in refusing {
                self.mover.on_body_error(set_id, &node, &entry).await;
            }
            if pending > 0 {
                self.settle_late(set_id, Arc::clone(&entry), replies, behind);
            }
            self.mover.note_written(set_id, entry.lsn).await;
            return Ok(entry.lsn);
        }
        if committed.is_empty() {
            let nobody = nobody_committed(
                refusing.len(),
                resend.len(),
                gaps,
                left_socket,
                self.mover.unsettled_below(set_id, entry.lsn).await,
            );
            if !matches!(nobody, Nobody::Unknown) {
                // Nothing can hold the entry: every copy rejected it, or no
                // send left a socket, or every copy is behind with nothing
                // pending to fill it. The entry never became history.
                let is_tip = self.mover.is_tip(set_id, entry.lsn).await;
                let explicit_rejection = !refusing.is_empty()
                    && refusing
                        .iter()
                        .all(|(_, err)| !crate::link::is_engine_or_io_text(&format!("{err:#}")));
                // Every copy refused the body itself: it is bad, not the
                // engine's state, and the caller is told so by the type.
                let bad_body = matches!(nobody, Nobody::Rejected) && explicit_rejection;
                if bad_body && !is_tip {
                    // A newer lsn is already issued (recover.md step 4). Rolling
                    // back would leave an lsn with no log row under it: fill it
                    // with an empty entry tagged `hole`, then the successors land.
                    // The hole task owns occupied and unsettled; this caller gets
                    // the rejection without waiting for ack copies to hold it.
                    self.mover
                        .queue_hole(set_id, entry.as_ref(), ack as usize, unsettle)
                        .await;
                    if let Some((_, err)) = refusing.into_iter().next() {
                        return Err(refused(err, bad_body));
                    }
                    anyhow::bail!("acked 0 of {ack}");
                }
                if is_tip {
                    // The head moves back when this lsn is still the tip. A copy
                    // that was not reached is `lagging` and is caught up later.
                    // `lost` is not called.
                    self.rollback_head(set_id, entry.as_ref()).await;
                } else {
                    // A newer lsn is already issued: rollback would be a no-op
                    // and leave the head past every copy. Rederive from
                    // `_repl:state` the way `load_set` does on restart.
                    self.mover.rederive_head(set_id).await;
                }
                drop(unsettle);
                if let Some((_, err)) = refusing.into_iter().next() {
                    return Err(refused(err, bad_body));
                }
                anyhow::bail!("acked 0 of {ack}");
            }
        }
        // Short of ack. A copy committed (the entry is history), a send left a
        // socket and went unanswered, or every copy is behind an earlier lsn
        // that is still unsettled. An unanswered send is an unknown outcome,
        // not a rollback: the entry may still land there (C1, D1), so the head
        // never moves back over it. The lsn stays occupied by this body until
        // `ack` copies hold it. A task owns the outcome, so a caller that
        // stops waiting does not leave the set stuck.
        //
        // Who waits for the task is the set's. A job's write (a commit set)
        // waits and gets `Ok(lsn)` once `ack` copies hold the entry (D1). The
        // caller of a shard set's write is the layout's pump, which must not
        // be held: it gets the error and the commit stays queued (scale.md,
        // write path step 4), while the task resends the same body. Its next
        // attempt finds the occupied lsn by this body's digest and returns at
        // once until the entry has landed.
        let shard = {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.occupied.insert(entry.lsn, digest);
                // Copies out of the live stream that may still take the entry
                // (including an `in_sync` copy skipped because `down` was stale,
                // e.g. right after `resolve_quorum` promoted a returning copy).
                for (node, copy) in &set.copies {
                    let known = committed.contains(node)
                        || resend.contains(node)
                        || refusing.iter().any(|(n, _)| n == node);
                    if !known && (copy.state == "lagging" || copy.state == "in_sync") {
                        resend.push(node.clone());
                    }
                }
                set.shard
            } else {
                false
            }
        };
        let mover = self.mover.clone();
        let settled_lsn = entry.lsn;
        let set_id = set_id.to_string();
        let settled = tokio::spawn(async move {
            let result = mover
                .settle_short(&set_id, entry, ack as usize, committed, refusing, resend)
                .await;
            drop(unsettle);
            result
        });
        if shard {
            anyhow::bail!(
                "the outcome of lsn {settled_lsn} is unknown: no copy answered and the entry left the socket; it is resent until {ack} copies hold it"
            );
        }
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
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await
    }

    /// The ack returned before every copy answered. A copy that later fails or
    /// times out is missing `lsn`: it goes `lagging` instead of staying in the
    /// live stream. A late `gap` starts its catch-up. A late `divergent` fails
    /// the copy and starts its repair, as one before ack does, unless the copy
    /// was behind on purpose when `lsn` was issued (`behind`): its catch-up
    /// was ahead of the entry on the lane and judges the copy itself
    /// (scale-audit M23). One task drains the replies still outstanding; they
    /// are not a task each.
    fn settle_late<F>(
        &self,
        set_id: &str,
        entry: Arc<Entry>,
        mut replies: FuturesUnordered<F>,
        behind: HashSet<String>,
    ) where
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
                        // A copy its catch-up carried past this entry answers
                        // it `divergent` (`applied_lsn > prev`) while holding
                        // the reference's history: that catch-up found any
                        // real divergence itself.
                        if behind.contains(&node) {
                            continue;
                        }
                        // Proof of divergence, as before ack: a shard is
                        // refilled from the commit set, any other copy is
                        // snapshotted from the reference. Marked `lagging`, a
                        // probe would catch the copy up onto its other
                        // history; not behind, it stayed `in_sync` and served
                        // that history (scale-audit M23).
                        mover.note_out(&set_id, &node, lsn).await;
                        continue;
                    }
                    Ok(_) => false,
                    Err(SendError::Transport(_)) => true,
                    Err(SendError::Resource(_)) => false,
                    // Rejected the body another copy committed.
                    Err(SendError::Body(_)) => {
                        mover.on_body_error(&set_id, &node, &entry).await;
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
                    &mover.lease,
                    &mover.holder,
                    mover.fence,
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
    /// Copies of a commit set that may hold history from before it restarted
    /// at this claim (review D8, C2): recorded when the claim restarts.
    fn remember_survivors(&self, set_id: &str, nodes: impl IntoIterator<Item = String>) {
        self.survivors
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entry(set_id.to_string())
            .or_default()
            .extend(nodes);
    }

    fn is_survivor(&self, set_id: &str, node: &str) -> bool {
        self.survivors
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(set_id)
            .is_some_and(|nodes| nodes.contains(node))
    }

    /// `failed` with the reason `survivor`, and one line that tells the
    /// operator how to export the copy before anything removes it. The copy
    /// is no target, no source, and no rebuild target from here on; the
    /// monitor and placement leave it alone, as they leave `version`.
    async fn quarantine_survivor(&self, set_id: &str, node: &str) {
        fail_at(
            &self.cluster,
            &self.sets,
            set_id,
            node,
            None,
            store::FailReason::Survivor,
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await;
        let seen = {
            let sets = self.sets.lock().await;
            sets.get(set_id).and_then(|set| {
                set.copies.get(node).map(|copy| {
                    (
                        copy.url.clone(),
                        copy.db(),
                        set.row.namespace.clone(),
                        copy.applied,
                    )
                })
            })
        };
        let Some((url, database, namespace, applied)) = seen else {
            eprintln!("surrealastic: {set_id} {node}: survivor of the restarted history; kept, failed/survivor, not rebuilt");
            return;
        };
        eprintln!(
            "surrealastic: {set_id} {node} ({url}, {namespace}/{database}): survivor of the restarted history, last seen at lsn {applied}; kept, failed/survivor, never written to or rebuilt. Export it before anything removes it: curl -sS -u {}:<password> -H 'surreal-ns: {namespace}' -H 'surreal-db: {database}' -H 'Accept: application/octet-stream' {url}/export -o {database}-{node}.surql",
            self.cluster.config().surreal_user
        );
    }

    /// A `divergent` reply. A shard is emptied and refilled from the commit
    /// set. Any other copy is snapshotted from the reference. The extra tail
    /// stays off the reference (divergence.md step 3, recover.md step 8).
    async fn note_out(&self, set_id: &str, node: &str, lsn: i64) {
        let _ = lsn;
        let shard = self
            .sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| set.shard);
        // This copy holds history from before the set restarted (review D8,
        // C2): it answered with data the claim never read. It is kept for
        // the operator, not rebuilt from the empty reference.
        if !shard && self.is_survivor(set_id, node) {
            self.quarantine_survivor(set_id, node).await;
            return;
        }
        // Mark `failed` before returning so no later write targets this copy
        // and readers stop using it after `NOTIFY repl_map`. The rebuild (which
        // reads the common point against its own source inside the snapshot,
        // scale-audit M24) and the refill run off the write path (review H19).
        fail_at(
            &self.cluster,
            &self.sets,
            set_id,
            node,
            None,
            store::FailReason::Divergent,
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await;
        let kind = if shard {
            Inherited::Refill
        } else {
            Inherited::Rebuild
        };
        spawn_repair(self.clone(), set_id.to_string(), node.to_string(), kind);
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
        let _ = store::set_copy_state(
            self.cluster.pool(),
            set_id,
            node,
            "refused",
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await;
    }

    /// The lowest shard cursor of the layout that owns this writer (H4).
    /// `None` with no layout hook, or while a shard's cursor is not known.
    async fn shard_floor(&self) -> Option<i64> {
        let fix = self.shard_fix()?;
        fix.commit_floor().await
    }

    fn shard_fix(&self) -> Option<Arc<dyn ShardFix>> {
        self.fix
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            .and_then(|fix| fix.upgrade())
    }

    /// Whether a repair of `kind` still has work on this copy: the writer
    /// runs, the copy is no survivor, the copy is still in the state the
    /// repair is for (`refused` for the ladder, `failed` otherwise), and a
    /// shard refill has its layout hook (scale-audit M8).
    async fn repair_pending(&self, set_id: &str, node: &str, kind: Inherited) -> bool {
        if self.stopped.load(Ordering::Relaxed) || self.is_survivor(set_id, node) {
            return false;
        }
        if kind == Inherited::Refill && self.shard_fix().is_none() {
            return false;
        }
        let wanted = if kind == Inherited::Refused {
            "refused"
        } else {
            "failed"
        };
        self.sets
            .lock()
            .await
            .get(set_id)
            .and_then(|set| set.copies.get(node))
            .is_some_and(|copy| copy.state == wanted)
    }

    /// Empty this shard copy and refill it from the commit set. With no layout
    /// hook the copy is `failed` and is not caught up from its other copy.
    async fn refill_shard(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let Some(fix) = self.shard_fix() else {
            fail_at(
                &self.cluster,
                &self.sets,
                set_id,
                node,
                None,
                store::FailReason::Divergent,
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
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
        let (namespace, copies) = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return;
            };
            (
                set.row.namespace.clone(),
                set.copies
                    .iter()
                    // A survivor holds history from before the restart (review
                    // D8, C2): it never defines the head.
                    .filter(|(node, _)| !self.is_survivor(set_id, node))
                    .map(|(node, copy)| (node.clone(), copy.url.clone(), copy.db()))
                    .collect::<Vec<_>>(),
            )
        };
        let bound = Duration::from_secs(2);
        let mut reached = Vec::new();
        let mut silent = Vec::new();
        for (node, url, database) in copies {
            let Ok(Ok(conn)) =
                tokio::time::timeout(bound, self.cluster.maint_conn(&node, &url)).await
            else {
                silent.push(node);
                continue;
            };
            let Ok(Ok((applied, applied_fence))) =
                tokio::time::timeout(bound, crate::link::state_of(&conn, &namespace, &database))
                    .await
            else {
                self.cluster.drop_maint_conn(&node, &conn).await;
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
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
    }

    /// Repair a `refused` copy, cheapest check first (divergence.md step 5).
    /// A shard's data step refills from the commit set. `lost` is not called.
    /// `node` answered `entry`, which another copy committed, with an error
    /// that is not a guard reply. That is a refusal only when the same entry
    /// fails the same way again on one resend (review M7): an engine error
    /// the classifier does not know must not make a copy `refused`, and then
    /// `failed` for good when it repeats after the rebuild. A refusal runs
    /// the repair ladder. A resend that applies leaves the copy in the live
    /// stream; one that answers anything else leaves it to catch-up.
    async fn on_body_error(&self, set_id: &str, node: &str, entry: &Arc<Entry>) {
        match self.send_entry(set_id, node, entry).await {
            Ok(reply) if matches!(reply.status, ApplyStatus::Ok | ApplyStatus::Already) => {
                let mut sets = self.sets.lock().await;
                if let Some(copy) = sets
                    .get_mut(set_id)
                    .and_then(|set| set.copies.get_mut(node))
                {
                    copy.applied = copy.applied.max(reply.applied_lsn.max(entry.lsn));
                }
            }
            Err(SendError::Body(_)) => {
                self.mark_refused(set_id, node).await;
                if let Err(err) = self.repair(set_id, node, entry).await {
                    eprintln!("surrealastic: repair {set_id} {node}: {err:#}");
                    // A transient failure (the reference unreachable, an
                    // export refused): the ladder runs again with a backoff
                    // while the copy stays `refused` (scale-audit M8).
                    retry_repair(
                        self.clone(),
                        set_id.to_string(),
                        node.to_string(),
                        Inherited::Refused,
                    );
                }
            }
            Ok(reply) if reply.status == ApplyStatus::Fenced => {
                self.stopped.store(true, Ordering::Relaxed);
            }
            Ok(reply) if matches!(reply.status, ApplyStatus::Gap { .. }) => {
                self.on_gap(set_id, node, entry.lsn).await;
            }
            _ => {
                let _ = mark_lagging(
                    &self.cluster,
                    &self.sets,
                    &self.lagged_at,
                    set_id,
                    node,
                    entry.lsn,
                    &self.lease,
                    &self.holder,
                    self.fence,
                )
                .await;
            }
        }
    }

    /// A copy `failed` for another engine version (review L3, D15), or for
    /// refusing the same body again after a rebuild (`refused_again`,
    /// scale-audit M8). When its version matches an in-sync copy's again, the
    /// upgrade is done: its rows are rebuilt (a refill for a shard, a snapshot
    /// otherwise), since what it refused under the other version never reached
    /// it. Otherwise it stays.
    async fn recheck_version(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let (copy_url, source, shard) = {
            let sets = self.sets.lock().await;
            let set = sets.get(set_id).context("set is not on this writer")?;
            let copy_url = set
                .copies
                .get(node)
                .map(|copy| copy.url.clone())
                .context("copy")?;
            let source = set
                .copies
                .iter()
                .find(|(id, copy)| id.as_str() != node && copy.state == "in_sync")
                .map(|(id, copy)| (id.clone(), copy.url.clone()));
            (copy_url, source, set.shard)
        };
        let Some((source, source_url)) = source else {
            return Ok(());
        };
        let theirs = self.version_of(set_id, &source, &source_url).await?;
        let mine = self.version_of(set_id, node, &copy_url).await?;
        if theirs != mine {
            return Ok(());
        }
        eprintln!("surrealastic: {set_id} {node}: versions match again ({mine}); rebuilding");
        if shard {
            self.refill_shard(set_id, node).await
        } else {
            self.rebuild(set_id, node).await
        }
    }

    /// Compare rows between the in-sync copies of `set_id` (review L3, D15).
    /// Logs that match do not prove rows match: a manual edit, a schema
    /// change outside the log, or an engine difference can leave them apart,
    /// and nothing notices until a later body is refused. For each data
    /// table, the row count and the first page of rows by id are compared
    /// with a reference copy, and only while both copies stay at the same
    /// `(applied_lsn, applied_fence)`: a check that sees either move is
    /// dropped, not counted. A copy that differs is `failed` as `divergent`
    /// and repaired (a refill for a shard, a snapshot otherwise). Logs and
    /// queues retention trims copy by copy (`_repl_log`, `_layout_commit`)
    /// are not compared. Returns the copies found to differ.
    async fn verify_rows(&self, set_id: &str) -> anyhow::Result<Vec<String>> {
        const SAMPLE: u32 = 50;
        let (namespace, shard, mut copies) = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return Ok(Vec::new());
            };
            let copies: Vec<(String, String, String)> = set
                .copies
                .iter()
                .filter(|(_, copy)| copy.state == "in_sync" && !copy.catching)
                .map(|(node, copy)| (node.clone(), copy.url.clone(), copy.db()))
                .collect();
            (set.row.namespace.clone(), set.shard, copies)
        };
        copies.sort_by(|a, b| {
            store::cmp_node_id(&a.0, &b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        if copies.len() < 2 {
            return Ok(Vec::new());
        }
        let (ref_node, ref_url, ref_db) = copies.remove(0);
        let state_sql = "SELECT applied_lsn, applied_fence FROM _repl:state;";
        let info = self
            .cluster
            .maint_json(&ref_node, &ref_url, &namespace, &ref_db, "INFO FOR DB;")
            .await?;
        let (tables, skipped, truncated) = filter_info_tables(&info, true, MAX_INFO_TABLES);
        if skipped > 0 {
            eprintln!(
                "surrealastic: {set_id} {ref_node}: skipping {skipped} non-bare table name(s) from INFO FOR DB"
            );
        }
        if truncated > 0 {
            eprintln!(
                "surrealastic: {set_id} {ref_node}: capping INFO FOR DB table list to {MAX_INFO_TABLES} ({truncated} omitted)"
            );
        }
        let mut differ = Vec::new();
        for (node, url, database) in copies {
            let before_ref = self
                .cluster
                .maint_json(&ref_node, &ref_url, &namespace, &ref_db, state_sql)
                .await?;
            let before = self
                .cluster
                .maint_json(&node, &url, &namespace, &database, state_sql)
                .await?;
            if before_ref != before {
                continue;
            }
            let mut mismatch = None;
            for table in &tables {
                let ident = crate::guard::quote_ident(table)?;
                let sql = format!(
                    "SELECT count() FROM {ident} GROUP ALL; SELECT * FROM {ident} ORDER BY id LIMIT {SAMPLE};"
                );
                let mine = self
                    .cluster
                    .maint_raw(&ref_node, &ref_url, &namespace, &ref_db, &sql)
                    .await?;
                let theirs = self
                    .cluster
                    .maint_raw(&node, &url, &namespace, &database, &sql)
                    .await?;
                if mine != theirs {
                    mismatch = Some(table.clone());
                    break;
                }
            }
            let after_ref = self
                .cluster
                .maint_json(&ref_node, &ref_url, &namespace, &ref_db, state_sql)
                .await?;
            let after = self
                .cluster
                .maint_json(&node, &url, &namespace, &database, state_sql)
                .await?;
            if after_ref != before_ref || after != before {
                continue;
            }
            let Some(table) = mismatch else {
                continue;
            };
            eprintln!(
                "surrealastic: {set_id} {node}: rows of `{table}` differ from {ref_node} at the same position; rebuilding"
            );
            #[cfg(feature = "fault")]
            self.cluster.note_row_mismatch();
            fail_at(
                &self.cluster,
                &self.sets,
                set_id,
                &node,
                None,
                store::FailReason::Divergent,
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
            differ.push(node);
        }
        for node in &differ {
            let kind = if shard {
                Inherited::Refill
            } else {
                Inherited::Rebuild
            };
            spawn_repair(self.clone(), set_id.to_string(), node.clone(), kind);
        }
        Ok(differ)
    }

    /// A copy a previous writer left `refused` (review M2). The entry it
    /// refused is the reference's at its `applied_lsn + 1`, and the usual
    /// ladder runs with it: version, schema, then data. When no copy holds
    /// that entry any more, either it was rolled back (the copy is at the
    /// head and is only caught up) or the log was trimmed (the data step runs
    /// directly: a refill for a shard, a snapshot otherwise).
    /// Start repairs for copies needing the ladder. On a shard set they need
    /// the layout's refill hook, so before it is set they are held for
    /// `set_shard_fix`.
    fn queue_repairs(&self, set_id: &str, shard: bool, jobs: Vec<(String, Inherited)>) {
        if jobs.is_empty() {
            return;
        }
        if shard {
            let slot = self.fix.lock().unwrap_or_else(|err| err.into_inner());
            if slot.is_none() {
                let mut pending = self
                    .pending_repairs
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                for (node, kind) in jobs {
                    pending.push((set_id.to_string(), node, kind));
                }
                return;
            }
        }
        for (node, kind) in jobs {
            spawn_repair(self.clone(), set_id.to_string(), node, kind);
        }
    }

    async fn repair_refused(&self, set_id: &str, node: &str) -> anyhow::Result<()> {
        let (namespace, head, shard, target, source) = {
            let sets = self.sets.lock().await;
            let set = sets.get(set_id).context("set is not on this writer")?;
            let target = set
                .copies
                .get(node)
                .map(|copy| (copy.url.clone(), copy.db()))
                .context("refused copy")?;
            let source = set
                .copies
                .iter()
                .find(|(id, copy)| {
                    id.as_str() != node && copy.state == "in_sync" && copy.applied >= set.head
                })
                .map(|(id, copy)| (id.clone(), copy.url.clone(), copy.db()));
            (
                set.row.namespace.clone(),
                set.head,
                set.shard,
                target,
                source,
            )
        };
        let conn = self.cluster.maint_conn(node, &target.0).await?;
        let (applied, applied_fence) = crate::link::state_of(&conn, &namespace, &target.1)
            .await
            .context("refused copy state")?;
        if applied >= head {
            // The entry it refused was rolled back. Nothing to resend.
            if source.is_some() {
                mark_lagging(
                    &self.cluster,
                    &self.sets,
                    &self.lagged_at,
                    set_id,
                    node,
                    applied,
                    &self.lease,
                    &self.holder,
                    self.fence,
                )
                .await?;
                let _ = self.start(set_id, node, None).await?;
            } else {
                // Single-copy set (or every copy was refused on the rolled-back
                // entry): no other in-sync source exists, and this copy is
                // already at or past the rolled-back head.
                self.mark_in_sync(set_id, node, applied).await;
            }
            return Ok(());
        }
        let Some((source, source_url, source_db)) = source else {
            anyhow::bail!("no in-sync copy at the head to repair {node} from");
        };
        let want = applied + 1;
        let source_conn = self.cluster.maint_conn(&source, &source_url).await?;
        let value = crate::link::query_logged(
            &source_conn,
            &namespace,
            &source_db,
            &format!("SELECT *, <string> id AS id FROM _repl_log:{want}..={want};"),
        )
        .await
        .context("refused entry")?;
        let entry = crate::layout::entries_from_log(&value, applied_fence)
            .with_context(|| format!("refused entry {want} of {set_id} on {node}"))?
            .into_iter()
            .find(|entry| entry.lsn == want && entry.tag != BASE_TAG);
        match entry {
            Some(entry) => self.repair(set_id, node, &Arc::new(entry)).await,
            None if shard => self.refill_shard(set_id, node).await,
            None => self.rebuild(set_id, node).await,
        }
    }

    async fn repair(&self, set_id: &str, node: &str, entry: &Arc<Entry>) -> anyhow::Result<()> {
        let (namespace, copies, shard) = {
            let sets = self.sets.lock().await;
            let set = sets.get(set_id).context("set is not on this writer")?;
            let shard = set.shard;
            // The copy that committed the entry (in sync, at or past its lsn,
            // the most advanced), then the refusing copy. With three copies
            // the first other copy may be down or behind (step 13).
            let source = set
                .copies
                .iter()
                .filter(|(id, copy)| {
                    id.as_str() != node
                        && copy.state == "in_sync"
                        && copy.applied >= entry.lsn
                        && !node_is_down(&self.down, id)
                })
                .max_by_key(|(_, copy)| copy.applied)
                .map(|(id, copy)| (id.clone(), copy.url.clone(), copy.db()));
            let refused = set
                .copies
                .get(node)
                .map(|copy| (node.to_string(), copy.url.clone(), copy.db()));
            let copies: Vec<(String, String, String)> = source.into_iter().chain(refused).collect();
            (set.row.namespace.clone(), copies, shard)
        };
        let Some((source, source_url, _)) = copies
            .iter()
            .find(|(id, _, _)| id != node)
            .map(|(id, url, database)| (id.clone(), url.clone(), database.clone()))
        else {
            anyhow::bail!("no copy that committed to compare {node} with");
        };
        let (refused_url, refused_db) = copies
            .iter()
            .find(|(id, _, _)| id == node)
            .map(|(_, url, database)| (url.clone(), database.clone()))
            .context("refused copy")?;
        let committed_version = self.version_of(set_id, &source, &source_url).await?;
        let refused_version = self.version_of(set_id, node, &refused_url).await?;
        if committed_version != refused_version {
            fail_at(
                &self.cluster,
                &self.sets,
                set_id,
                node,
                None,
                store::FailReason::Version,
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
            return Ok(());
        }
        let before = self
            .schema_info(&refused_url, node, &namespace, &refused_db)
            .await?;
        self.ensure_copies(set_id, &namespace, &copies).await?;
        let after = self
            .schema_info(&refused_url, node, &namespace, &refused_db)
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
            // This writer lost the lease; the copy did not refuse anything.
            Ok(reply) if reply.status == ApplyStatus::Fenced => anyhow::bail!("fenced"),
            Ok(_) | Err(SendError::Body(_)) => {
                fail_at(
                    &self.cluster,
                    &self.sets,
                    set_id,
                    node,
                    None,
                    store::FailReason::RefusedAgain,
                    &self.lease,
                    &self.holder,
                    self.fence,
                )
                .await;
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
            Ok(reply) if reply.status == ApplyStatus::Fenced => anyhow::bail!("fenced"),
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
        // An inherited `refused` copy is resent an entry the previous writer
        // issued: the guard checks this writer's fence, as catch-up does.
        tx.send(Job::Entry {
            entry: Arc::clone(entry),
            writer_fence: self.fence,
            resend: true,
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
        let _ = store::set_copy_state(
            self.cluster.pool(),
            set_id,
            node,
            "in_sync",
            &self.lease,
            &self.holder,
            self.fence,
        )
        .await;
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
        let (tables, skipped, truncated) = filter_info_tables(&db, false, MAX_INFO_TABLES);
        if skipped > 0 {
            eprintln!(
                "surrealastic: {node} {namespace}/{database}: skipping {skipped} non-bare table name(s) from INFO FOR DB"
            );
        }
        if truncated > 0 {
            eprintln!(
                "surrealastic: {node} {namespace}/{database}: capping INFO FOR DB table list to {MAX_INFO_TABLES} ({truncated} omitted)"
            );
        }
        let mut text = normalize_info(&db);
        for table in tables {
            let quoted = crate::guard::quote_ident(&table)?;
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
        copies: &[(String, String, String)],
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
        for (node, url, database) in copies {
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
            let _ = store::set_copy_state(
                self.cluster.pool(),
                set_id,
                node,
                "in_sync",
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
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

    /// Read `_repl:state` from every copy and set the head to the reference
    /// `load_set` elects. On an `ack` > 1 set the head moves only once
    /// `read_set_need` member copies answered (D15, scale-audit M25): the
    /// answers overlap the acknowledged entries, so one copy's unacknowledged
    /// tip is not the head and no acked copy is caught up from it. The tip is
    /// `reference_of`'s pick, verified against the other logs when the tips
    /// differ: a copy whose extra tail disagrees on a shared fence is `failed`
    /// and repaired, never the reference. A copy at the head is `in_sync`; a
    /// copy behind it is caught up. A rederive that could not move the head
    /// (too few answers, no reference) left it where it was (review M4). Run it
    /// again before the set is used. `true` when it ran.
    async fn rederive_if_pending(&self, set_id: &str) -> bool {
        let pending = self
            .sets
            .lock()
            .await
            .get(set_id)
            .is_some_and(|set| set.rederive);
        if pending {
            self.rederive_head(set_id).await;
        }
        pending
    }

    async fn rederive_head(&self, set_id: &str) {
        let (namespace, ack, copies, members, shard, targets) = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return;
            };
            (
                set.row.namespace.clone(),
                set.row.ack,
                set.copies.len(),
                set.copies
                    .values()
                    .filter(|copy| copy.state != "joining")
                    .count(),
                set.shard,
                set.copies
                    .iter()
                    // A survivor holds history from before the restart (review
                    // D8, C2): it never defines the head.
                    .filter(|(node, _)| !self.is_survivor(set_id, node))
                    .map(|(node, copy)| {
                        (
                            node.clone(),
                            copy.url.clone(),
                            copy.db(),
                            copy.state.clone(),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let bound = Duration::from_secs(2);
        let mut read = Vec::new();
        for (node, url, database, pg_state) in targets {
            let Ok(Ok(conn)) =
                tokio::time::timeout(bound, self.cluster.maint_conn(&node, &url)).await
            else {
                continue;
            };
            let answer = tokio::time::timeout(
                bound,
                crate::link::repl_state_row(&conn, &namespace, &database),
            )
            .await;
            let Ok(answer) = answer else {
                self.cluster.drop_maint_conn(&node, &conn).await;
                continue;
            };
            // A statement error is not applied 0 (recover-5 H1): the copy did
            // not answer.
            let Some((applied, applied_fence, row)) = state_answer(answer) else {
                self.cluster.drop_maint_conn(&node, &conn).await;
                continue;
            };
            read.push(Seen {
                node,
                url,
                database,
                applied,
                applied_fence,
                pg_state,
                row,
            });
        }
        if !rederive_has_quorum(ack, copies, members, &read) {
            // Nothing to derive from, or too few answers to overlap the acked
            // entries (scale-audit M25). Keep the head, and try again when the
            // set is used (review M4): the copies that answer then fix it.
            if let Some(set) = self.sets.lock().await.get_mut(set_id) {
                set.rederive = true;
            }
            return;
        }
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        let (reference, extras) =
            elect_reference(&self.cluster, &namespace, batch, ack, copies, &read, shard).await;
        let Some(reference) = reference else {
            if let Some(set) = self.sets.lock().await.get_mut(set_id) {
                set.rederive = true;
            }
            return;
        };
        let (head, head_fence) = (reference.applied, reference.applied_fence);
        let mut behind = Vec::new();
        let mut at_head = Vec::new();
        {
            let mut sets = self.sets.lock().await;
            let Some(set) = sets.get_mut(set_id) else {
                return;
            };
            set.head = head;
            set.head_fence = head_fence;
            set.rederive = false;
            for seen in &read {
                if let Some(copy) = set.copies.get_mut(&seen.node) {
                    copy.applied = seen.applied;
                }
            }
            for seen in &read {
                let Some(copy) = set.copies.get(&seen.node) else {
                    continue;
                };
                if refused_or_failed(&copy.state) || copy.catching {
                    continue;
                }
                if seen.applied < head {
                    behind.push(seen.node.clone());
                } else if (seen.applied, seen.applied_fence) == (head, head_fence)
                    // A `joining` copy is filled by catch-up, which makes it
                    // `in_sync`; an empty head is not a fill (D15, review C2).
                    && copy.state != "joining"
                {
                    at_head.push((seen.node.clone(), seen.applied));
                }
                // A copy above the head, or at its lsn under another fence,
                // is neither: the next write judges it (`divergent`).
            }
        }
        // The extra tails are `failed` before any catch-up picks its source,
        // and repaired off the write path as a `divergent` reply repairs a
        // copy (divergence.md step 3).
        for (node, common) in &extras {
            fail_at(
                &self.cluster,
                &self.sets,
                set_id,
                node,
                Some(*common),
                store::FailReason::Divergent,
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
        for (node, applied) in at_head {
            self.mark_in_sync(set_id, &node, applied).await;
        }
        for node in behind {
            let _ = self.start(set_id, &node, None).await;
        }
        let kind = if shard {
            Inherited::Refill
        } else {
            Inherited::Rebuild
        };
        for (node, _) in extras {
            spawn_repair(self.clone(), set_id.to_string(), node, kind);
        }
    }

    /// `rederive_head` behind a boxed future. It starts catch-ups, and a
    /// catch-up's `finish` calls it: `finish` cannot name the future of a
    /// function that reaches back into `finish` that way.
    fn rederive_head_boxed<'a>(&'a self, set_id: &'a str) -> crate::hooks::BoxFut<'a, ()> {
        Box::pin(self.rederive_head(set_id))
    }

    /// Every copy rejected `entry` and a newer lsn is already issued (recover.md
    /// step 4). Queue an empty entry tagged `hole` at the same lsn, with the
    /// same `prev`, then return. A background task lands it on `ack` copies so
    /// the successors already on the lanes can apply after it. The rejected
    /// body is not used. `unsettle` stays held until the hole settles, so a
    /// successor that answers `gap` waits instead of giving up.
    async fn queue_hole(&self, set_id: &str, entry: &Entry, ack: usize, unsettle: Unsettle) {
        let hole = Arc::new(Entry {
            lsn: entry.lsn,
            prev: entry.prev,
            prev_fence: entry.prev_fence,
            fence: self.fence,
            tag: HOLE_TAG.to_string(),
            at: iso_now(),
            body: Body::new(),
        });
        {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                set.occupied.insert(entry.lsn, hole.body.digest());
            }
        }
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
            let lanes: Vec<(String, LaneTx)> = {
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
                        writer_fence: hole.fence,
                        resend: true,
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
        let mut uncommitted_rounds = 0_u32;
        let mut timeouts: HashMap<String, u32> = HashMap::new();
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
                    self.on_body_error(set_id, &node, &entry).await;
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
                        writer_fence: entry.fence,
                        resend: true,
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
                            // The body is history: a copy that rejected it does
                            // not hold the state its log claims. This round may
                            // be the one that confirmed the entry, so the loop
                            // head never saw a committed copy.
                            let nodes: Vec<String> =
                                refusing.drain(..).map(|(node, _)| node).collect();
                            for node in nodes {
                                self.on_body_error(set_id, &node, &entry).await;
                            }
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
                        } else if let Err(err) = &result {
                            if is_timeout(err) {
                                *timeouts.entry(node.clone()).or_insert(0) += 1;
                            }
                            if err.is_transport() {
                                self.cluster.disconnect(&node).await;
                            }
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
            if committed.is_empty() && round > 0 {
                uncommitted_rounds += 1;
                if uncommitted_rounds >= MAX_UNCOMMITTED_RESENDS {
                    let mut refused_jobs = Vec::new();
                    for (node, count) in &timeouts {
                        if *count >= MAX_UNCOMMITTED_RESENDS {
                            self.mark_refused(set_id, node).await;
                            refused_jobs.push((node.clone(), Inherited::Refused));
                        }
                    }
                    let shard = {
                        let mut sets = self.sets.lock().await;
                        if let Some(set) = sets.get_mut(set_id) {
                            if set.head == lsn {
                                set.head = entry.prev;
                                set.head_fence = entry.prev_fence;
                            }
                            set.occupied.remove(&lsn);
                            set.shard
                        } else {
                            false
                        }
                    };
                    self.gate.notify_waiters();
                    self.queue_repairs(set_id, shard, refused_jobs);
                    anyhow::bail!(
                        "lsn {lsn} did not commit after {uncommitted_rounds} resend rounds"
                    );
                }
            }
            pending = still;
        }
    }

    /// A copy answered `gap`: it is behind. When it was in the live stream, its
    /// catch-up starts now on its lane. The write path does not wait for it and
    /// does not dial: the lane runs the job.
    async fn on_gap(&self, set_id: &str, node: &str, lsn: i64) {
        // The head may name an lsn no copy holds: rederive it first. That
        // starts the catch-up of every copy behind the head it finds.
        if self.rederive_if_pending(set_id).await {
            return;
        }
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
                    &self.lease,
                    &self.holder,
                    self.fence,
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
        let (to, write_lagging, pin_from) = {
            let mut sets = self.sets.lock().await;
            let set = sets.get_mut(set_id).context("set is not on this writer")?;
            if set.quorum_pending && from.is_none() {
                anyhow::bail!("quorum pending");
            }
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
                Some((pinned, url, applied)) if pinned != node => {
                    let database = set
                        .copies
                        .get(&pinned)
                        .map(|copy| copy.db())
                        .unwrap_or_else(|| set.row.database.clone());
                    Some((pinned, url, applied, database))
                }
                _ => set
                    .copies
                    .iter()
                    .filter(|(other, copy)| {
                        // A `joining` copy is still being filled (step 12).
                        other.as_str() != node
                            && !copy.catching
                            && !refused_or_failed(&copy.state)
                            && copy.state != "joining"
                            && !node_is_down(&self.down, other)
                    })
                    .max_by_key(|(_, copy)| (copy.state == "in_sync", copy.applied))
                    .map(|(other, copy)| {
                        (other.clone(), copy.url.clone(), copy.applied, copy.db())
                    }),
            };
            let set_database = set.row.database.clone();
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
            if copy.catching {
                return Ok(None);
            }
            if refused_or_failed(&copy.state) {
                anyhow::bail!(
                    "copy {node} of {set_id} is {}; it is repaired, not caught up",
                    copy.state
                );
            }
            let joining = copy.state == "joining";
            // The job reads the log from this copy's next entry, or from
            // just past what is already deleted (then it snapshots).
            let pin_from = (copy.applied + 1).max(set.trimmed + 1);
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
                    set_database,
                    holder: self.holder.clone(),
                    writer_fence: self.fence,
                    rebuild: false,
                    joining,
                    shard,
                    commit,
                    survivor: self.is_survivor(set_id, node),
                    owner: self.owner.clone(),
                    schema,
                    #[cfg(feature = "fault")]
                    reads: Arc::clone(&self.reads),
                    rejected: Arc::clone(&self.rejected),
                    stopped: Arc::clone(&self.stopped),
                    down: Arc::clone(&self.down),
                    cancelled: Arc::clone(&copy.cancelled),
                    switched: Arc::new(AtomicBool::new(false)),
                    reply: lane_tx,
                }))
                .map_err(|_| anyhow::anyhow!("lane closed"))?;
            (to, write_lagging, pin_from)
        };
        if write_lagging {
            let _ = store::set_copy_state(
                self.cluster.pool(),
                set_id,
                node,
                "lagging",
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
        let (done_tx, done_rx) = oneshot::channel();
        let pin = self.pin(set_id, pin_from);
        let mover = self.clone();
        let set_id = set_id.to_string();
        let node = node.to_string();
        tokio::spawn(async move {
            // Held until `finish`: retention keeps what this job still reads.
            let _pin = pin;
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
        // A survivor of a restarted history is never snapshotted over
        // (review D8, C2), whichever path asked for the rebuild: a live
        // `divergent` reply or a catch-up that found another history.
        if self.is_survivor(set_id, node) {
            self.quarantine_survivor(set_id, node).await;
            anyhow::bail!(
                "{node} of {set_id} is a survivor of the restarted history: kept, not rebuilt"
            );
        }
        let (lane_tx, lane_rx) = oneshot::channel();
        let switched = Arc::new(AtomicBool::new(false));
        let (to, pin_from) = {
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
                    other.as_str() != node
                        && !copy.catching
                        && !refused_or_failed(&copy.state)
                        && copy.state != "joining"
                        && !node_is_down(&self.down, other)
                })
                .max_by_key(|(_, copy)| (copy.state == "in_sync", copy.applied))
                .map(|(other, copy)| (other.clone(), copy.url.clone(), copy.applied, copy.db()));
            let set_database = set.row.database.clone();
            let Some(source) = source else {
                anyhow::bail!("no reference to rebuild {node} of {set_id} from");
            };
            // The snapshot's `L0` is at least the source's position now, and
            // the catch-up after it reads from there.
            let pin_from = source.2 + 1;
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
            copy.catching = true;
            copy.behind_since = None;
            copy.tx
                .send(Job::CatchUp(CatchUp {
                    set_id: set_id.to_string(),
                    to,
                    source: Some(source),
                    set_database,
                    holder: self.holder.clone(),
                    writer_fence: self.fence,
                    rebuild: true,
                    joining: false,
                    shard,
                    commit,
                    survivor: false,
                    owner: self.owner.clone(),
                    schema,
                    #[cfg(feature = "fault")]
                    reads: Arc::clone(&self.reads),
                    rejected: Arc::clone(&self.rejected),
                    stopped: Arc::clone(&self.stopped),
                    down: Arc::clone(&self.down),
                    cancelled: Arc::clone(&copy.cancelled),
                    switched: Arc::clone(&switched),
                    reply: lane_tx,
                }))
                .map_err(|_| anyhow::anyhow!("lane closed"))?;
            (to, pin_from)
        };
        let _pin = self.pin(set_id, pin_from);
        let result = lane_rx
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("lane closed")));
        if switched.load(Ordering::Acquire) {
            self.switched_in(set_id, node).await;
        }
        self.finish(set_id, node, to, result).await
    }

    /// The rebuild switched this copy to the database built from the
    /// reference: the divergent one is gone, and the copy is merely behind. A
    /// `failed` copy is `lagging` from here, in memory and in Postgres, so a
    /// tail that cannot run now (its node is `down`) leaves it to the probe's
    /// catch-up instead of `failed` for good (scale-audit M8).
    async fn switched_in(&self, set_id: &str, node: &str) {
        let was_failed = {
            let mut sets = self.sets.lock().await;
            match sets
                .get_mut(set_id)
                .and_then(|set| set.copies.get_mut(node))
            {
                Some(copy) if copy.state == "failed" => {
                    copy.state = "lagging".to_string();
                    true
                }
                _ => false,
            }
        };
        if was_failed {
            let _ = store::set_copy_state(
                self.cluster.pool(),
                set_id,
                node,
                "lagging",
                &self.lease,
                &self.holder,
                self.fence,
            )
            .await;
        }
    }

    /// Every `REPL_CATCHUP_BATCH` committed entries, when the schedule is on.
    async fn note_written(&self, set_id: &str, lsn: i64) {
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        if lsn > 0 && lsn % batch == 0 {
            self.retain_scheduled(set_id).await;
        }
    }

    /// Catch `node` up after the claim returned without it (review M6). The
    /// job is retried with a backoff until the copy is at the head, it is
    /// `refused` or `failed` (its repair owns it), or the writer stops, so a
    /// copy left behind always has an owner (recover-5 M4).
    fn fill_in_background(&self, set_id: &str, node: &str, from: Option<(String, String, i64)>) {
        let mover = self.clone();
        let set_id = set_id.to_string();
        let node = node.to_string();
        tokio::spawn(async move {
            let mut from = from;
            let mut wait = Duration::from_secs(1);
            loop {
                if mover.stopped.load(Ordering::Relaxed) {
                    return;
                }
                let done = {
                    let sets = mover.sets.lock().await;
                    match sets.get(&set_id) {
                        Some(set) => set.copies.get(&node).is_none_or(|copy| {
                            refused_or_failed(&copy.state)
                                || (copy.state == "in_sync"
                                    && !copy.catching
                                    && copy.applied >= set.head)
                        }),
                        None => true,
                    }
                };
                if done {
                    return;
                }
                match mover.start(&set_id, &node, from.take()).await {
                    Ok(Some(job)) => {
                        if matches!(job.await, Ok(Ok(()))) {
                            return;
                        }
                    }
                    // Another job is on the lane: wait for it, then look again.
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("surrealastic: fill {set_id} {node}: {err:#}");
                    }
                }
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(30));
            }
        });
    }

    /// A log longer than `REPL_LOG_ALERT` entries or larger than
    /// `REPL_LOG_ALERT_BYTES` bytes logs one alert (review L2, H14). On a
    /// commit set, `_layout_commit` is counted alongside `_repl_log`. Graph
    /// `_repl_log` rows are not trimmed before step 14 archives them, and a
    /// range delete returns disk only when RocksDB compacts, so this is how an
    /// operator learns the log is growing.
    async fn alert_log_size(&self, set_id: &str) {
        let entry_limit = i64::try_from(self.cluster.config().log_alert).unwrap_or(i64::MAX);
        let byte_limit = self.cluster.config().log_alert_bytes;
        if entry_limit <= 0 && byte_limit == 0 {
            return;
        }
        let Some((namespace, commit, mem_entries, copies)) = ({
            let sets = self.sets.lock().await;
            sets.get(set_id).map(|set| {
                let copies: Vec<(String, String, String)> = set
                    .copies
                    .iter()
                    .map(|(node, copy)| (node.clone(), copy.url.clone(), copy.db()))
                    .collect();
                (
                    set.row.namespace.clone(),
                    set.commit,
                    (set.head - set.trimmed).max(0),
                    copies,
                )
            })
        }) else {
            return;
        };
        let (entries, bytes) = match self.measure_log_size(&namespace, commit, &copies).await {
            Some((db_entries, db_bytes)) => (db_entries, db_bytes),
            None => (mem_entries, 0),
        };
        let alert = log_size_alert(entries, bytes, entry_limit, byte_limit);
        let fired = {
            let mut sets = self.sets.lock().await;
            let Some(set) = sets.get_mut(set_id) else {
                return;
            };
            let Some(alert) = alert else {
                set.log_alerted = false;
                return;
            };
            if set.log_alerted {
                return;
            }
            set.log_alerted = true;
            alert
        };
        #[cfg(feature = "fault")]
        self.cluster.note_log_alert();
        match fired {
            LogAlert::Bytes { bytes, limit } => {
                eprintln!(
                    "surrealastic: ALERT {set_id}: its log holds {bytes} bytes ({entries} entries), past REPL_LOG_ALERT_BYTES ({limit}); graph logs are kept until step 14 archives them"
                );
            }
            LogAlert::Entries { entries, limit } => {
                eprintln!(
                    "surrealastic: ALERT {set_id}: its log holds {entries} entries ({bytes} bytes), past REPL_LOG_ALERT ({limit}); graph logs are kept until step 14 archives them"
                );
            }
        }
    }

    /// Measure `_repl_log` (and `_layout_commit` on a commit set) row count and
    /// serialized byte size in one aggregate on a maintenance connection, with
    /// its own timeout budget so a large table does not trip `PROBE_DIAL`.
    async fn measure_log_size(
        &self,
        namespace: &str,
        commit: bool,
        copies: &[(String, String, String)],
    ) -> Option<(i64, u64)> {
        const ALERT_SIZE_TIMEOUT: Duration = Duration::from_secs(30);
        let sql = if commit {
            "RETURN { log: (SELECT count() AS n, math::sum(string::len(<string> body)) AS bytes FROM _repl_log GROUP ALL), commit: (SELECT count() AS n, math::sum(string::len(<string> items)) AS bytes FROM _layout_commit GROUP ALL) };"
        } else {
            "SELECT count() AS n, math::sum(string::len(<string> body)) AS bytes FROM _repl_log GROUP ALL;"
        };
        for (node, url, database) in copies {
            let Ok(Ok(conn)) =
                tokio::time::timeout(ALERT_SIZE_TIMEOUT, self.cluster.maint_conn(node, url)).await
            else {
                continue;
            };
            match tokio::time::timeout(
                ALERT_SIZE_TIMEOUT,
                crate::link::query_json(&conn, namespace, database, sql),
            )
            .await
            {
                Ok(Ok(value)) => return Some(parse_log_size(&value)),
                Ok(Err(_)) | Err(_) => {
                    self.cluster.drop_maint_conn(node, &conn).await;
                }
            }
        }
        None
    }

    /// Keep `set_id`'s log from `from` on until the returned pin drops.
    pub(crate) fn pin(&self, set_id: &str, from: i64) -> LogPin {
        let id = self.next_pin.fetch_add(1, Ordering::Relaxed);
        self.pins
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .entry(set_id.to_string())
            .or_default()
            .push((id, from.max(1), Instant::now()));
        LogPin {
            pins: Arc::clone(&self.pins),
            set_id: set_id.to_string(),
            id,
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
    /// delete per copy that answers. On a graph commit set without `trim_graph`,
    /// `_layout_commit` is still trimmed by its own floor while `_repl_log` is
    /// left in place until step 14 archives it (review H14 / D9). A queued
    /// commit's item bodies are read from `_repl_log` at that lsn (audit D7),
    /// so a later log trim must not pass the oldest `_layout_commit` row.
    pub async fn retain(&self, set_id: &str) -> anyhow::Result<()> {
        self.alert_log_size(set_id).await;
        let plan = {
            let sets = self.sets.lock().await;
            let Some(set) = sets.get(set_id) else {
                return Ok(());
            };
            if set.copies.is_empty() || set.head <= 0 {
                return Ok(());
            }
            let trim_log =
                !(set.commit && set.row.pool == "graph" && !self.cluster.config().trim_graph);
            let floor = set
                .copies
                .values()
                .map(|copy| copy.applied)
                .min()
                .unwrap_or(0);
            TrimPlan {
                namespace: set.row.namespace.clone(),
                commit: set.commit,
                trim_log,
                head: set.head,
                trimmed: set.trimmed,
                commit_trimmed: set.commit_trimmed,
                floor,
                copies: set
                    .copies
                    .iter()
                    .map(|(node, copy)| (node.clone(), copy.url.clone(), copy.db()))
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
        // `decided` is every copy's applied tip, or further when a retain limit
        // says so. The log keeps that tip row unless the limit has already
        // passed it, so a later claim can still compare `(lsn, fence)`.
        // `_layout_commit` is deleted through `decided`.
        let cap_or_age = cap.max(aged);
        let mut decided = plan.floor.max(cap_or_age).min(plan.head);
        let graph_decided = decided;
        let mut log_through = if cap_or_age > plan.floor {
            decided
        } else {
            plan.floor.saturating_sub(1)
        };
        // A running catch-up, snapshot, refill, or replay still reads from its
        // pin: the limits wait for it (review M5, D9).
        let limit = {
            let pins = self.pins.lock().unwrap_or_else(|err| err.into_inner());
            pins.get(set_id)
                .and_then(|list| pinned_limit(list, pin_age(self.cluster.config())))
        };
        if let Some(limit) = limit {
            if decided > limit || log_through > limit {
                eprintln!(
                    "surrealastic: retain {set_id}: held at {limit} by a running job (head {})",
                    plan.head
                );
            }
            decided = decided.min(limit);
            log_through = log_through.min(limit);
        }
        // `_layout_commit` is the shards' queue, not the graph copies' log: it
        // keeps every commit after the lowest shard cursor, bounded by the
        // same limits (review H4, D4). With no layout hook yet (the claim of
        // the commit set, before `Layout::open` reads the cursors) the floor
        // is unknown, and only the limits trim it.
        let commit_through = if plan.commit {
            let floor = self.shard_floor().await;
            layout_commit_through(graph_decided, floor, cap_or_age, limit)
        } else {
            0
        };
        // A queued commit's item bodies live in `_repl_log` at that lsn (D7).
        // The log must not be deleted past the queue: a shard still behind
        // `commit_through` replays those rows.
        if plan.commit && commit_through < decided {
            decided = commit_through;
            log_through = log_through.min(commit_through);
        }
        let log_new = plan.trim_log && decided > 0 && decided > plan.trimmed;
        let commit_new = commit_through > 0 && commit_through > plan.commit_trimmed;
        if !log_new && !commit_new {
            return Ok(());
        }
        let mut sql = String::new();
        if log_new && log_through > 0 {
            sql.push_str(&format!("DELETE _repl_log:..={log_through};"));
        }
        if commit_new {
            sql.push_str(&format!(" DELETE _layout_commit:..={commit_through};"));
        }
        if sql.trim().is_empty() {
            if log_new {
                let mut sets = self.sets.lock().await;
                if let Some(set) = sets.get_mut(set_id) {
                    set.trimmed = set.trimmed.max(decided);
                }
            }
            return Ok(());
        }
        let mut deleted = 0_u32;
        for (node, url, database) in &plan.copies {
            // A maintenance statement on its own connection: a cancelled
            // delete drops that socket, not the one live entries use (L7).
            let deleted_ok = self
                .cluster
                .maint_raw(node, url, &plan.namespace, database, &sql)
                .await;
            if deleted_ok.is_ok() {
                self.cluster.note_trim();
                deleted += 1;
            }
        }
        if deleted > 0 {
            let mut sets = self.sets.lock().await;
            if let Some(set) = sets.get_mut(set_id) {
                if log_new {
                    set.trimmed = set.trimmed.max(decided);
                }
                if commit_new {
                    set.commit_trimmed = set.commit_trimmed.max(commit_through);
                }
            }
        }
        Ok(())
    }

    /// Highest lsn whose `at` is older than `REPL_LOG_RETAIN_SECS`. `0` when
    /// nothing is that old, or the read does not answer. The cutoff is taken
    /// on the copy (`time::now()` in the query), not on this writer's clock: a
    /// writer whose clock runs ahead must not trim entries a lagging copy
    /// still needs (review L6).
    async fn aged_through(&self, plan: &TrimPlan) -> i64 {
        let secs = i64::try_from(self.cluster.config().log_retain.as_secs()).unwrap_or(i64::MAX);
        if secs <= 0 {
            return plan.head;
        }
        let sql = format!(
            "SELECT VALUE id FROM _repl_log WHERE at < time::now() - duration::from::secs({secs}) ORDER BY id DESC LIMIT 1;"
        );
        let mut aged = 0;
        for (node, url, database) in &plan.copies {
            let Ok(value) = self
                .cluster
                .maint_json(node, url, &plan.namespace, database, &sql)
                .await
            else {
                continue;
            };
            // Every copy holds the same `at` for an lsn (the writer's stamp
            // replicates with the entry), but a copy behind holds fewer rows:
            // the cut is the highest any copy that answers reports, not the
            // first one's, which was set order.
            aged = aged.max(first_lsn(&value).unwrap_or(0));
        }
        aged
    }

    /// The job ended. At `to` the copy is `in_sync` again: every entry after
    /// `to` is already queued behind the job on its lane. On error it stays
    /// `lagging` for the probe, save a copy that refused the same replayed
    /// entry twice: `refused`, for the repair ladder (scale-audit M9).
    /// `refused` stays refused. A `failed` copy that reached `to` was rebuilt
    /// and is a live target again. A copy that left the set while the job ran
    /// (scale-audit L16) is written nothing, backoff included.
    ///
    /// The copy's position is where the job found it (`reached`), never the
    /// job's `to`. A copy found above the head the writer issued holds
    /// entries the writer never handed out: the head is rederived from the
    /// copies, so the next lsn is not one that copy already holds (C1).
    async fn finish(
        &self,
        set_id: &str,
        node: &str,
        to: i64,
        result: anyhow::Result<i64>,
    ) -> anyhow::Result<()> {
        match result {
            Ok(reached) => {
                let down = node_is_down(&self.down, node);
                let mut above_head = false;
                // A copy whose node went `down` while the job ran goes
                // `lagging` in memory. Postgres follows when the row said
                // something else (`failed`, `joining`), so the two agree
                // until the probe catches the copy up (scale-audit M8).
                let mut write_lagging = false;
                let revive = {
                    let mut sets = self.sets.lock().await;
                    if let Some(set) = sets.get_mut(set_id) {
                        above_head = reached > set.head;
                    }
                    if let Some(copy) = sets
                        .get_mut(set_id)
                        .and_then(|set| set.copies.get_mut(node))
                    {
                        copy.catching = false;
                        copy.refused_replay = None;
                        copy.applied = copy.applied.max(reached);
                        // `refused` stays out until its own repair. A `failed`
                        // copy that reached `to` was rebuilt from the reference
                        // and is a live target again (divergence.md step 3).
                        // A copy whose node went `down` while the job ran
                        // stays `lagging`: it gets no live entries (review M5).
                        if copy.state == "refused" {
                            false
                        } else if down {
                            write_lagging = matches!(copy.state.as_str(), "failed" | "joining");
                            copy.state = "lagging".to_string();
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
                    store::set_copy_state(
                        self.cluster.pool(),
                        set_id,
                        node,
                        "in_sync",
                        &self.lease,
                        &self.holder,
                        self.fence,
                    )
                    .await?;
                } else if write_lagging {
                    let _ = store::set_copy_state(
                        self.cluster.pool(),
                        set_id,
                        node,
                        "lagging",
                        &self.lease,
                        &self.holder,
                        self.fence,
                    )
                    .await;
                }
                if reached >= to {
                    self.retain_scheduled(set_id).await;
                }
                if above_head && !down {
                    self.rederive_head_boxed(set_id).await;
                }
                Ok(())
            }
            Err(err) => {
                if catch_up_survivor(&err) {
                    // It answered with data from before the restart (review
                    // D8, C2): `failed`/`survivor`, kept, never rebuilt.
                    {
                        let mut sets = self.sets.lock().await;
                        if let Some(copy) = sets
                            .get_mut(set_id)
                            .and_then(|set| set.copies.get_mut(node))
                        {
                            copy.catching = false;
                        }
                    }
                    self.quarantine_survivor(set_id, node).await;
                    return Err(err);
                }
                if let Some(common) = catch_up_divergent(&err) {
                    // Not behind: its tip is another history. The same repair
                    // as a live `divergent` reply: a shard copy is refilled
                    // from the commit set, any other copy is rebuilt from the
                    // reference, and a commit set hands its tail to `lost`.
                    let shard = {
                        let mut sets = self.sets.lock().await;
                        let set = sets.get_mut(set_id);
                        let shard = set.as_ref().is_some_and(|set| set.shard);
                        if let Some(copy) = set.and_then(|set| set.copies.get_mut(node)) {
                            copy.catching = false;
                        }
                        shard
                    };
                    eprintln!(
                        "surrealastic: {set_id} {node}: divergent at catch-up, common {common}"
                    );
                    fail_at(
                        &self.cluster,
                        &self.sets,
                        set_id,
                        node,
                        Some(common),
                        store::FailReason::Divergent,
                        &self.lease,
                        &self.holder,
                        self.fence,
                    )
                    .await;
                    let kind = if shard {
                        Inherited::Refill
                    } else {
                        Inherited::Rebuild
                    };
                    spawn_repair(self.clone(), set_id.to_string(), node.to_string(), kind);
                    return Err(err);
                }
                if let Some(lsn) = catch_up_refused(&err) {
                    let again = {
                        let mut sets = self.sets.lock().await;
                        match sets
                            .get_mut(set_id)
                            .and_then(|set| set.copies.get_mut(node))
                        {
                            Some(copy) => {
                                let again = copy.refused_replay == Some(lsn);
                                copy.refused_replay = if again { None } else { Some(lsn) };
                                again
                            }
                            None => false,
                        }
                    };
                    if again {
                        // The copy refused the same replayed entry twice: as
                        // a body refused again on the live path's resend, that
                        // is a refusal. The repair loop owns the copy from
                        // here and runs the ladder (version, `ensure` and one
                        // resend, a rebuild or a refill; scale-audit M9). One
                        // refusal leaves it `lagging` for the next job: a
                        // transient error is not a refusal.
                        eprintln!("surrealastic: {set_id} {node}: replay refused twice at {lsn}");
                        self.mark_refused(set_id, node).await;
                        spawn_repair(
                            self.clone(),
                            set_id.to_string(),
                            node.to_string(),
                            Inherited::Refused,
                        );
                        return Err(err);
                    }
                }
                let present = {
                    let mut sets = self.sets.lock().await;
                    match sets
                        .get_mut(set_id)
                        .and_then(|set| set.copies.get_mut(node))
                    {
                        Some(copy) => {
                            copy.catching = false;
                            if !refused_or_failed(&copy.state) {
                                copy.state = "lagging".to_string();
                            }
                            true
                        }
                        None => false,
                    }
                };
                // A copy placement removed while the job ran gets no backoff
                // (scale-audit L16): `remove_copy` cleared it, and an entry
                // would hold back a copy placed on that node later.
                if present {
                    self.back_off(set_id, node).await;
                }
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

#[allow(clippy::too_many_arguments)]
async fn mark_lagging(
    cluster: &Cluster,
    sets: &Mutex<HashMap<String, SetRt>>,
    lagged_at: &Mutex<HashMap<String, i64>>,
    set_id: &str,
    node: &str,
    lsn: i64,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<()> {
    {
        let mut sets = sets.lock().await;
        if let Some(set) = sets.get_mut(set_id) {
            if let Some(copy) = set.copies.get_mut(node) {
                copy.state = "lagging".to_string();
            }
        }
    }
    store::set_copy_state(
        cluster.pool(),
        set_id,
        node,
        "lagging",
        lease,
        holder,
        fence,
    )
    .await?;
    lagged_at
        .lock()
        .await
        .entry(node.to_string())
        .or_insert(lsn);
    Ok(())
}

/// A catch-up that found the target's tip off the source's history ends
/// with this, then the common lsn.
const CATCH_UP_DIVERGENT: &str = "catch-up divergent, common ";

/// A catch-up whose copy refused a replayed body ends with this, then the lsn.
const CATCH_UP_REFUSED: &str = "catch-up refused at lsn ";

/// Start of a catch-up's error when its copy answered with data and is a
/// recorded survivor of the restarted history (review D8, C2).
const CATCH_UP_SURVIVOR: &str = "catch-up refused: survivor of the restarted history at lsn ";

/// How a catch-up ends whose copy placement removed while it was queued or
/// running (scale-audit L16). Not a transport error, nor a refusal.
const CATCH_UP_CANCELLED: &str = "catch-up cancelled: copy removed from the set";

fn catch_up_survivor(err: &anyhow::Error) -> bool {
    format!("{err:#}").contains(CATCH_UP_SURVIVOR)
}

/// The common lsn from a catch-up that found the target divergent.
fn catch_up_divergent(err: &anyhow::Error) -> Option<i64> {
    catch_up_lsn(err, CATCH_UP_DIVERGENT)
}

/// The lsn a catch-up was refused at, when its copy refused a replayed body.
fn catch_up_refused(err: &anyhow::Error) -> Option<i64> {
    catch_up_lsn(err, CATCH_UP_REFUSED)
}

/// The number that follows `marker` at the start of the catch-up's error.
fn catch_up_lsn(err: &anyhow::Error, marker: &str) -> Option<i64> {
    let text = format!("{err:#}");
    let rest = text.split(marker).nth(1)?;
    rest.chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

async fn log_fence(
    conn: &crate::link::Conn,
    namespace: &str,
    database: &str,
    lsn: i64,
) -> anyhow::Result<Option<i64>> {
    let value = crate::link::query_json(
        conn,
        namespace,
        database,
        &format!("SELECT VALUE fence FROM ONLY _repl_log:{lsn};"),
    )
    .await?;
    Ok(first_lsn(&value))
}

/// `None` when the target's tip `(applied, fence)` is on the source's
/// history, or when the source cannot tell (its row at `applied` is trimmed or
/// not there yet, and its own tip is elsewhere). Otherwise the highest lsn at
/// or below which both logs agree: the common point. Rows a log no longer
/// holds stop the walk there.
async fn divergence_point(
    target: &crate::link::Conn,
    target_db: &str,
    source: &crate::link::Conn,
    source_db: &str,
    namespace: &str,
    applied: i64,
    fence: i64,
) -> anyhow::Result<Option<i64>> {
    let at_source = match log_fence(source, namespace, source_db, applied).await? {
        Some(at) => at,
        None => {
            let (source_applied, source_fence) =
                crate::link::state_of(source, namespace, source_db).await?;
            if source_applied != applied {
                return Ok(None);
            }
            source_fence
        }
    };
    if at_source == fence {
        return Ok(None);
    }
    let floor = applied.saturating_sub(10_000).max(0);
    let mut high = applied - 1;
    while high > floor {
        let low = (high - 500 + 1).max(floor + 1);
        let mine = crate::link::log_fences(target, namespace, target_db, low, high).await?;
        let theirs = crate::link::log_fences(source, namespace, source_db, low, high).await?;
        for lsn in (low..=high).rev() {
            match (mine.get(&lsn), theirs.get(&lsn)) {
                (Some(m), Some(t)) if m == t => return Ok(Some(lsn)),
                (Some(_), Some(_)) => {}
                _ => return Ok(Some(lsn)),
            }
        }
        high = low - 1;
    }
    Ok(Some(floor))
}

/// Bound on each read that finds the common point of a copy and the copy its
/// rebuild exports from.
const COMMON_POINT_BOUND: Duration = Duration::from_secs(2);

async fn fences_within(
    conn: &crate::link::Conn,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<BTreeMap<i64, i64>> {
    tokio::time::timeout(
        COMMON_POINT_BOUND,
        crate::link::log_fences(conn, namespace, database, from, to),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!("log rows {from}..={to} did not answer within {COMMON_POINT_BOUND:?}")
    })?
    .with_context(|| format!("log rows {from}..={to}"))
}

/// The highest lsn the copy (at `copy_at`) and the source still share, for
/// the extra tail a commit-set rebuild reports (divergence.md step 4). The
/// tip rows are compared first; a mismatch pages down in `batch` windows, as
/// the claim does (review H12). A copy that only trails the source shares its
/// own tip. Two logs that share no row (trimmed past each other) leave the
/// copy everything above the source's tip (review M1). A read that fails or
/// does not answer within `COMMON_POINT_BOUND` is an error: the rebuild is
/// retried rather than completed without `lost` (scale-audit M24).
async fn common_point_with(
    copy: &crate::link::Conn,
    copy_db: &str,
    copy_at: i64,
    source: &crate::link::Conn,
    source_db: &str,
    namespace: &str,
    batch: i64,
) -> anyhow::Result<i64> {
    let (source_at, _) = tokio::time::timeout(
        COMMON_POINT_BOUND,
        crate::link::state_of(source, namespace, source_db),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!("the source's state did not answer within {COMMON_POINT_BOUND:?}")
    })?
    .context("source state")?;
    let tip = copy_at.min(source_at);
    if tip == 0 {
        return Ok(0);
    }
    let left_tip = fences_within(source, namespace, source_db, tip, tip).await?;
    let right_tip = fences_within(copy, namespace, copy_db, tip, tip).await?;
    if let (Some(l), Some(r)) = (left_tip.get(&tip), right_tip.get(&tip)) {
        if l == r {
            return Ok(tip);
        }
    }
    let mut lowest_shared = if left_tip.contains_key(&tip) && right_tip.contains_key(&tip) {
        Some(tip)
    } else {
        None
    };
    let mut high = tip - 1;
    while high >= 1 {
        let low = (high - batch + 1).max(1);
        let left = fences_within(source, namespace, source_db, low, high).await?;
        let right = fences_within(copy, namespace, copy_db, low, high).await?;
        for lsn in (low..=high).rev() {
            match (left.get(&lsn), right.get(&lsn)) {
                (Some(l), Some(r)) if l == r => return Ok(lsn),
                (Some(_), Some(_)) => lowest_shared = Some(lsn),
                _ => {}
            }
        }
        if left.is_empty() || right.is_empty() {
            break;
        }
        high = low - 1;
    }
    Ok(lowest_shared.map(|lsn| lsn - 1).unwrap_or(source_at))
}

fn node_is_down(down: &std::sync::Mutex<HashSet<String>>, node: &str) -> bool {
    down.lock()
        .unwrap_or_else(|err| err.into_inner())
        .contains(node)
}

/// Tag of the empty entry that fills an lsn every copy rejected while a newer
/// lsn was already issued. An owner's `lost` never receives it.
pub const HOLE_TAG: &str = "hole";

/// Tag of the one log row a refill writes at the lsn it aligns to. The fence
/// matches the reference at that lsn. The body is not replayed and `lost`
/// does not receive the tag.
pub const BASE_TAG: &str = "base";

/// Partition the contiguous prefix of `sizes` starting at `from` into
/// `(start, end)` windows whose body sizes sum to at most `budget` bytes.
/// Always includes at least one entry in a window so a single entry larger
/// than `REPL_CATCHUP_BYTES` still advances catch-up (review H13).
fn byte_windows(sizes: &[(i64, u64)], from: i64, budget: u64) -> Vec<(i64, i64)> {
    let mut windows = Vec::new();
    let mut expected = from;
    let mut cur: Option<(i64, i64, u64)> = None;
    for &(lsn, bytes) in sizes {
        if lsn < from {
            continue;
        }
        if lsn != expected {
            break;
        }
        expected = lsn.saturating_add(1);
        match cur {
            None => cur = Some((lsn, lsn, bytes)),
            Some((start, _, acc)) if acc.saturating_add(bytes) <= budget => {
                cur = Some((start, lsn, acc.saturating_add(bytes)));
            }
            Some((start, end, _)) => {
                windows.push((start, end));
                cur = Some((lsn, lsn, bytes));
            }
        }
    }
    if let Some((start, end, _)) = cur {
        windows.push((start, end));
    }
    windows
}

/// Consume a `_repl_log` JSON reply into owned rows sorted in descending lsn
/// order so the caller can `pop()` ascending entries and drop each raw row as
/// soon as its entry is parsed (review H13).
fn take_log_rows_rev(value: serde_json::Value) -> anyhow::Result<Vec<serde_json::Value>> {
    let mut rows = match value {
        serde_json::Value::Array(rows) => rows,
        obj @ serde_json::Value::Object(_) => vec![obj],
        serde_json::Value::Null => Vec::new(),
        _ => anyhow::bail!("the log range did not return rows"),
    };
    rows.sort_by_key(|row| {
        std::cmp::Reverse(crate::link::log_row_lsn(row.get("id")).unwrap_or(i64::MAX))
    });
    Ok(rows)
}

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

pub(crate) fn refused_or_failed(state: &str) -> bool {
    state == "refused" || state == "failed"
}

#[allow(clippy::too_many_arguments)]
async fn fail_at(
    cluster: &Cluster,
    sets: &Sets,
    set_id: &str,
    node: &str,
    common: Option<i64>,
    reason: store::FailReason,
    lease: &str,
    holder: &str,
    fence: i64,
) {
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
    let _ = store::fail_copy(cluster.pool(), set_id, node, reason, lease, holder, fence).await;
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
    /// Shared with `CopyRt`. `snapshot` replaces it after the fenced switch.
    database: Arc<std::sync::Mutex<String>>,
    node_id: String,
    url: String,
    #[cfg_attr(not(feature = "fault"), allow(dead_code))]
    slot: String,
    /// Jobs in this lane's queue the lane has not taken yet (`LaneTx`).
    queued: Arc<AtomicU64>,
    sends: Arc<AtomicU64>,
    inflight: Arc<AtomicU32>,
    peak: Arc<AtomicU32>,
    applied: Arc<Notify>,
}

/// The database a rebuild of `node`'s copy fills under `fence`:
/// `{set}__{node}__f{fence}`, or that name with `b` when the copy already
/// serves it. A writer that lost the lease builds under its older fence, so
/// it never removes a name that a later writer serves or is building.
pub fn built_database(set_database: &str, node: &str, current: &str, fence: i64) -> String {
    let first = format!("{set_database}__{node}__f{fence}");
    if current == first {
        format!("{first}b")
    } else {
        first
    }
}

/// The fence a database of `node`'s copy was built under. The set's own name
/// and the unfenced `{set}__{node}` of earlier builds count as 0. `None` for a
/// name that is not this copy's.
pub(crate) fn built_fence(set_database: &str, node: &str, name: &str) -> Option<i64> {
    if name == set_database {
        return Some(0);
    }
    let rest = name.strip_prefix(&format!("{set_database}__{node}"))?;
    if rest.is_empty() {
        return Some(0);
    }
    let digits = rest.strip_prefix("__f")?;
    let digits = digits.strip_suffix('b').unwrap_or(digits);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Every database name in `namespace` on this node.
pub(crate) async fn namespace_databases(
    conn: &crate::link::Conn,
    namespace: &str,
    any_database: &str,
) -> anyhow::Result<Vec<String>> {
    let info = crate::link::query_json_last(conn, namespace, any_database, "INFO FOR NS;")
        .await
        .context("info for ns")?;
    Ok(info
        .get("databases")
        .and_then(|value| value.as_object())
        .map(|names| names.keys().cloned().collect())
        .unwrap_or_default())
}

/// Remove `node`'s databases for this set built under a fence below `fence`,
/// other than `current`, the one the copy serves. A build that crashed, or a
/// previous database whose removal failed, goes at the next build under a
/// newer fence. Best effort: an error leaves the names for the next build.
pub(crate) async fn sweep_built(
    conn: &crate::link::Conn,
    namespace: &str,
    set_database: &str,
    node: &str,
    current: &str,
    fence: i64,
) {
    let names = match namespace_databases(conn, namespace, current).await {
        Ok(names) => names,
        Err(err) => {
            eprintln!("surrealastic: sweep {set_database} on {node}: {err:#}");
            return;
        }
    };
    for name in names {
        if name == current {
            continue;
        }
        if !built_fence(set_database, node, &name).is_some_and(|built| built < fence) {
            continue;
        }
        if let Err(err) = drop_database(conn, namespace, &name).await {
            eprintln!("surrealastic: sweep {name} on {node}: {err:#}");
        }
    }
}

pub(crate) async fn drop_database(
    conn: &crate::link::Conn,
    namespace: &str,
    database: &str,
) -> anyhow::Result<()> {
    let ns = crate::guard::quote_ident(namespace)?;
    let db = crate::guard::quote_ident(database)?;
    crate::link::exec(
        conn,
        &format!("USE NS {ns}; REMOVE DATABASE IF EXISTS {db};"),
    )
    .await?;
    Ok(())
}

/// Remove the database `node`'s copy of `set_id` served before its switch,
/// one `map_reload` interval later (scale-audit M14). A router's cached map
/// names that database until its next reload, which the interval covers; a
/// read that reaches it meanwhile finds it, not a statement error that no
/// failover covers. Nothing is held during the wait. Then the copy's rebuild
/// lock is taken again, so no rebuild of this copy is between the name it
/// chose and its switch, and the name is removed only if the copy does not
/// serve it: under one fence a third rebuild serves the name the second one
/// left. A failure leaves the name to the next build's `sweep_built`.
pub(crate) fn drop_previous_later(
    cluster: &Cluster,
    set_id: &str,
    node: &str,
    url: &str,
    namespace: &str,
    database: &str,
) {
    let cluster = cluster.clone();
    let set_id = set_id.to_string();
    let node = node.to_string();
    let url = url.to_string();
    let namespace = namespace.to_string();
    let database = database.to_string();
    let delay = cluster.config().map_reload;
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let stays = |why: String| {
            eprintln!("surrealastic: {set_id} on {node}: previous database {database} stays: {why}")
        };
        let _build = cluster.copy_build(&set_id, &node).await;
        let served = match cluster.copies(&set_id).await {
            Ok(copies) => copies
                .into_iter()
                .any(|copy| copy.node_id == node && copy.database == database),
            Err(err) => return stays(format!("{err:#}")),
        };
        if served {
            return;
        }
        let conn = match cluster.maint_conn(&node, &url).await {
            Ok(conn) => conn,
            Err(err) => return stays(format!("{err:#}")),
        };
        if let Err(err) = drop_database(&conn, &namespace, &database).await {
            stays(format!("{err:#}"));
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_lane(
    cluster: Cluster,
    namespace: String,
    database: Arc<std::sync::Mutex<String>>,
    node_id: String,
    url: String,
    slot: String,
    mut rx: mpsc::UnboundedReceiver<Job>,
    queued: Arc<AtomicU64>,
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
        queued,
        sends,
        inflight,
        peak,
        applied,
    };
    tokio::spawn(async move {
        while let Some(job) = rx.recv().await {
            // Taken off the queue (scale-audit L8).
            lane.queued.fetch_sub(1, Ordering::Relaxed);
            match job {
                Job::Entry {
                    entry,
                    writer_fence,
                    resend,
                    reply,
                } => {
                    let result = lane.send(entry, writer_fence, resend).await;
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
    /// fence check; the entry keeps its own fence. `fresh`: the send wants the
    /// copy's real answer and dials past a kept dial failure (`Job::Entry`).
    async fn send(
        &self,
        entry: Arc<Entry>,
        writer_fence: i64,
        fresh: bool,
    ) -> Result<ApplyReply, SendError> {
        enter(&self.inflight, &self.peak);
        self.sends.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "fault")]
        self.cluster.count_send(&self.slot);
        #[cfg(feature = "fault")]
        if self.cluster.take_rejected_entry(&self.slot, entry.lsn) {
            self.leave_send();
            return Err(SendError::Body(anyhow::anyhow!(
                "the copy rejected the body again (fault)"
            )));
        }
        #[cfg(feature = "fault")]
        let fault = self.cluster.take_fault(&self.slot);
        #[cfg(feature = "fault")]
        match fault {
            Some(Fault::RejectEntry) => {
                self.cluster.note_rejected_entry(&self.slot, entry.lsn);
                self.leave_send();
                return Err(SendError::Body(anyhow::anyhow!(
                    "the copy rejected the body (fault)"
                )));
            }
            Some(Fault::RejectEntrySlow) => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.cluster.note_rejected_entry(&self.slot, entry.lsn);
                self.leave_send();
                return Err(SendError::Body(anyhow::anyhow!(
                    "the copy rejected the body (fault, slow)"
                )));
            }
            Some(Fault::DropConnection) => {
                self.leave_send();
                return Err(unreached("connection reset (fault)"));
            }
            Some(Fault::DropConnectionSlowOnce) => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.leave_send();
                return Err(unreached("connection reset (fault)"));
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
            Some(
                Fault::DropReplyOnce
                | Fault::StateFence(_)
                | Fault::StateMovingLsn
                | Fault::TruncateExport,
            )
            | None => {}
            Some(Fault::HoldSend) => {
                self.cluster.note_hold(&self.slot);
                while self.cluster.peek_fault(&self.slot) == Some(Fault::HoldSend) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        // Raised once the request is handed to the socket: a send that stops
        // before that wrote nothing to the copy.
        let sent = Arc::new(AtomicBool::new(false));
        let apply = tokio::spawn({
            let lane = self.clone();
            let entry = Arc::clone(&entry);
            let sent = Arc::clone(&sent);
            async move {
                // The dial and the sign-in: a failure here wrote nothing. A
                // resend dials even past the failure kept for the node.
                let dial = async {
                    if fresh {
                        lane.cluster.conn_fresh(&lane.node_id, &lane.url).await
                    } else {
                        lane.cluster.conn(&lane.node_id, &lane.url).await
                    }
                };
                let conn = match tokio::time::timeout(Duration::from_secs(8), dial).await {
                    Ok(Ok(conn)) => conn,
                    Ok(Err(err)) => return Err(unreached(err)),
                    Err(_) => return Err(unreached("timed out")),
                };
                let database = lane.db();
                // The 8 s send timeout starts after `conn.gate` is acquired,
                // not when the job is dequeued (H10, D4).
                crate::link::apply_past_the_gate(
                    &conn,
                    &lane.namespace,
                    &database,
                    &entry,
                    writer_fence,
                    Some(&sent),
                    Some(Duration::from_secs(8)),
                )
                .await
            }
        });
        let result = match apply.await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(err)) => {
                if err.is_transport() && sent.load(Ordering::Acquire) {
                    self.cluster.disconnect(&self.node_id).await;
                }
                Err(err)
            }
            Err(err) => {
                self.cluster.disconnect(&self.node_id).await;
                Err(if sent.load(Ordering::Acquire) {
                    SendError::Transport(anyhow::anyhow!(err))
                } else {
                    unreached(err)
                })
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
    /// wiped) gets the replication tables, then the owner schema, then starts
    /// from a snapshot of the source when the source is past 0 (`joining`) or
    /// more than one batch ahead, replaying from `L0 + 1` (scale-audit D13);
    /// below that it replays from 1.
    async fn catch_up(&self, job: &CatchUp) -> anyhow::Result<i64> {
        // The copy left the set while the job waited on its lane: nothing is
        // read or sent for it (scale-audit L16).
        if job.cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("{CATCH_UP_CANCELLED}");
        }
        // Drop the previous job's ranges for this set. Production does not
        // compile the log; under `fault` only the current job is kept.
        #[cfg(feature = "fault")]
        job.reads
            .lock()
            .await
            .insert(job.set_id.clone(), Vec::new());
        let conn = self.cluster.maint_conn(&self.node_id, &self.url).await?;
        let target = self.db();
        let (mut applied, mut fence) =
            crate::link::state_of(&conn, &self.namespace, &target).await?;
        // A copy recorded as a survivor of the restarted history that answers
        // with data is kept for the operator: never caught up, never a
        // source, never rebuilt (review D8, C2). Its tip looks "not behind"
        // to a source that was wiped, so it is refused before anything reads
        // its log or touches its schema. One that answers empty was wiped
        // since: it is filled like any empty copy.
        if job.survivor && applied > 0 {
            anyhow::bail!("{CATCH_UP_SURVIVOR}{applied}");
        }
        // The log schema as this release writes it (`_repl_log.digest`). A
        // copy whose rows an earlier release wrote has no such field yet: a
        // row replayed onto it would be stored without its digest, and the
        // guard would have nothing to compare at that lsn from then on. It
        // runs before the reference is read for the last time, not between
        // that read and the replay: a reference that stops answering in that
        // gap leaves the replay's first read on a socket that never answers
        // (`a_gone_reference_abandons_the_tip`, 2026-12-09).
        crate::link::ensure(&conn, &self.namespace, &target).await?;
        // The target's tip must be the source's history at that lsn before
        // its fence anchors the replay, or before "already at the head" is
        // believed. A copy that missed the claim (paused, say) can hold an
        // entry a later writer replaced at the same lsn: replaying after it
        // would join two histories (step 13).
        if !job.rebuild && applied > 0 {
            if let Some((source_node, source_url, _, source_db)) = job.source.clone() {
                if let Ok(source) = self.cluster.maint_conn(&source_node, &source_url).await {
                    if let Some(common) = divergence_point(
                        &conn,
                        &target,
                        &source,
                        &source_db,
                        &self.namespace,
                        applied,
                        fence,
                    )
                    .await?
                    {
                        anyhow::bail!("{CATCH_UP_DIVERGENT}{common}");
                    }
                }
            }
        }
        if !job.rebuild {
            if applied == 0 {
                crate::link::ensure(&conn, &self.namespace, &target).await?;
                if !job.schema.is_empty() {
                    crate::link::raw(
                        &conn,
                        &self.namespace,
                        &target,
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
        let (source_node, source_url, _, source_db) = match job.source.clone() {
            Some(source) => source,
            None if job.shard => anyhow::bail!("no catch-up source"),
            None => anyhow::bail!("no other copy to catch up from"),
        };
        let source = match self.cluster.maint_conn(&source_node, &source_url).await {
            Ok(conn) => conn,
            Err(err) if job.shard => {
                let _ = err;
                anyhow::bail!("no catch-up source");
            }
            Err(err) => return Err(err.context("catch-up source")),
        };
        let batch = i64::from(self.cluster.config().catchup_batch.max(1));
        let max_bytes = self.cluster.config().catchup_bytes.max(1);
        let mut waiting_since: Option<Instant> = None;
        let mut snapshotted = false;
        let mut to = job.to;
        let remembered = job
            .source
            .as_ref()
            .map(|(_, _, applied, _)| *applied)
            .unwrap_or(0);
        if job.rebuild {
            // The copy is ahead, or its fence disagrees. Import the reference
            // into a second database and switch to it before any replay.
            // `needed` is 0: the reference is the history, even when this
            // copy's tip is higher.
            let (l0, l0_fence) = self
                .snapshot(job, &source, &source_url, &source_db, 0)
                .await?;
            applied = l0;
            fence = l0_fence;
            snapshotted = true;
            let (now, _) = crate::link::state_of(&source, &self.namespace, &source_db)
                .await
                .context("rebuild source after snapshot")?;
            if now > to {
                to = now;
            }
        }
        if !job.rebuild && applied == 0 {
            // An empty copy starts from a snapshot of the source instead of a
            // replay of its whole log (scale-audit D13): a `joining` copy
            // (placement added it) whenever the source is past 0, any other
            // once the source is more than one batch ahead. Only `L0 + 1..=to`
            // is replayed after it, while `_repl_log:1` is still retained.
            // A short backlog replays from 1: no export for one batch of work.
            // The source's position is read here, not remembered: one that is
            // still at 0 has nothing to fill this copy with.
            let (source_at, _) = crate::link::state_of(&source, &self.namespace, &source_db)
                .await
                .context("catch-up source state")?;
            if source_at > 0 && (job.joining || source_at > batch) {
                let (l0, l0_fence) = self
                    .snapshot(job, &source, &source_url, &source_db, 1)
                    .await?;
                applied = l0;
                fence = l0_fence;
                snapshotted = true;
                let (now, _) = crate::link::state_of(&source, &self.namespace, &source_db)
                    .await
                    .context("catch-up source after snapshot")?;
                if now > to {
                    to = now;
                }
            }
        }
        while applied < to {
            // Subscribe before the source read so an apply on the source
            // during that read cannot be missed. Enabled at once: the source
            // wakes waiters with `notify_waiters`, which keeps no permit, so
            // one before the first poll would be lost and the wait would run
            // to `SOURCE_WAIT` (review L9).
            let wait = self.applied.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            if job.stopped.load(Ordering::Relaxed) {
                anyhow::bail!("writer stopped");
            }
            if job.cancelled.load(Ordering::Relaxed) {
                anyhow::bail!("{CATCH_UP_CANCELLED}");
            }
            if node_is_down(&job.down, &self.node_id) {
                anyhow::bail!("node {} is down", self.node_id);
            }
            let from = applied + 1;
            let end = applied.saturating_add(batch).min(to);
            // Size the count-page first on the maintenance socket without
            // transferring bodies, then fetch bodies in windows under
            // `REPL_CATCHUP_BYTES` (review H13, D4).
            let sizes = crate::link::log_sizes(&source, &self.namespace, &source_db, from, end)
                .await
                .context("catch-up source read")?;
            let windows = byte_windows(&sizes, from, max_bytes);
            let mut moved = false;
            for (w_from, w_end) in windows {
                if job.stopped.load(Ordering::Relaxed) {
                    anyhow::bail!("writer stopped");
                }
                if job.cancelled.load(Ordering::Relaxed) {
                    anyhow::bail!("{CATCH_UP_CANCELLED}");
                }
                if node_is_down(&job.down, &self.node_id) {
                    anyhow::bail!("node {} is down", self.node_id);
                }
                #[cfg(feature = "fault")]
                job.reads
                    .lock()
                    .await
                    .entry(job.set_id.clone())
                    .or_default()
                    .push((w_from, w_end));
                // The id as a string: a record id does not convert to JSON, and
                // a row that still does not convert is an error, not text to
                // parse. Read on the maintenance socket (D4 / H10).
                let value = crate::link::query_logged(
                    &source,
                    &self.namespace,
                    &source_db,
                    &format!("SELECT *, <string> id AS id FROM _repl_log:{w_from}..={w_end};"),
                )
                .await
                .context("catch-up source read")?;
                let mut rows = take_log_rows_rev(value)?;
                while let Some(row) = rows.pop() {
                    // Parse one entry at a time and drop the raw JSON row
                    // before sending (review H13). A body that does not parse
                    // fails the job at its row, naming the lsn: the entries
                    // before it landed, and it is never replayed as an empty
                    // body (review H3).
                    let parsed = crate::layout::entry_from_log(&row, fence)
                        .with_context(|| format!("catch-up {} on {}", job.set_id, self.node_id))?;
                    drop(row);
                    let Some(entry) = parsed else {
                        continue;
                    };
                    if entry.lsn != applied + 1 {
                        break;
                    }
                    // A refill checkpoint anchors the fence comparison. It is
                    // not the body that was applied at this lsn, so it is not
                    // replayed.
                    if entry.tag == BASE_TAG {
                        break;
                    }
                    let entry = Arc::new(entry);
                    match self.send(Arc::clone(&entry), job.writer_fence, true).await {
                        Ok(reply)
                            if matches!(reply.status, ApplyStatus::Ok | ApplyStatus::Already) =>
                        {
                            applied = entry.lsn;
                            fence = entry.fence;
                            moved = true;
                        }
                        Ok(reply) => {
                            anyhow::bail!(
                                "catch-up at lsn {} replied {:?}",
                                entry.lsn,
                                reply.status
                            )
                        }
                        Err(err) if err.is_transport() || err.is_resource() => {
                            return Err(anyhow::Error::from(err).context("catch-up send"));
                        }
                        Err(err) => {
                            job.rejected.fetch_add(1, Ordering::Relaxed);
                            // `finish` tells the second refusal of one lsn by
                            // this marker (scale-audit M9).
                            return Err(anyhow::Error::from(err)
                                .context(format!("{CATCH_UP_REFUSED}{}", entry.lsn)));
                        }
                    }
                }
                drop(rows);
                if applied < w_end {
                    break;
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
            let (source_now, _) = crate::link::state_of(&source, &self.namespace, &source_db)
                .await
                .context("catch-up source state")?;
            // The writer's view of the source can sit ahead of the row. A real
            // `L0` below `from` then refuses the snapshot before the target is
            // touched. A view that is merely behind is corrected by this read.
            if from <= source_now || from <= remembered {
                if snapshotted {
                    anyhow::bail!("catch-up source log has no entry {from}, even after a snapshot");
                }
                let (l0, l0_fence) = self
                    .snapshot(job, &source, &source_url, &source_db, from)
                    .await?;
                snapshotted = true;
                applied = l0;
                fence = l0_fence;
                waiting_since = None;
                let (now, _) = crate::link::state_of(&source, &self.namespace, &source_db)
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
    fn db(&self) -> String {
        self.database
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    /// Import the reference into a second database on this node, then point
    /// `repl_copy` at it while this process still holds the lease fence. A
    /// lost lease drops the new database and leaves the live one serving.
    async fn snapshot(
        &self,
        job: &CatchUp,
        source: &crate::link::Conn,
        source_url: &str,
        source_db: &str,
        needed: i64,
    ) -> anyhow::Result<(i64, i64)> {
        // The copy's rebuild lock first, then a build slot on its node: a
        // build never waits for a lock while it holds a slot, so slot holders
        // always finish (review M8, M13). No other rebuild of this copy runs
        // in this process until this one has switched: two would choose the
        // same name. The previous database is removed later, and that removal
        // takes the lock again to re-read the name.
        let _build = self.cluster.copy_build(&job.set_id, &self.node_id).await;
        let _slot = self.cluster.build_slot(&self.node_id).await;
        let (l0, l0_fence) = crate::link::state_of(source, &self.namespace, source_db)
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
            .snapshot_hold_point(crate::cluster::SnapshotStage::L0, &job.stopped)
            .await
            .then_some(())
            .context("writer stopped")?;
        // A copy placement removed meanwhile is not exported for: the target
        // is still unchanged here (scale-audit L16).
        if job.cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("{CATCH_UP_CANCELLED}");
        }
        // Test hook (scale-audit M16): a source that dies mid-export. The
        // export must fail here, before anything is imported, so the copy
        // keeps its database.
        #[cfg(feature = "fault")]
        let truncated = matches!(
            self.cluster.peek_fault(&self.slot),
            Some(crate::cluster::Fault::TruncateExport)
        );
        #[cfg(feature = "fault")]
        let dump = if truncated {
            crate::http::export_truncated(
                self.cluster.config(),
                source_url,
                &self.namespace,
                source_db,
                32,
            )
            .await
        } else {
            crate::http::export(
                self.cluster.config(),
                source_url,
                &self.namespace,
                source_db,
            )
            .await
        };
        #[cfg(not(feature = "fault"))]
        let dump = crate::http::export(
            self.cluster.config(),
            source_url,
            &self.namespace,
            source_db,
        )
        .await;
        let dump = dump.context("snapshot export")?;
        self.cluster.note_dump(dump.len());
        // The extra tail is still on the live database. `lost` reads it here,
        // and that database is removed only after the switch. The common
        // point comes from `source`, the copy this snapshot exports from: the
        // catch-up opened it and `L0` proved it answers (scale-audit M24).
        report_lost(self, job, source, source_db).await?;
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::Export, &job.stopped)
            .await
            .then_some(())
            .context("writer stopped")?;
        // The name this copy serves comes from Postgres, not the lane's memory:
        // only a lease holder switches it, so a stale memory cannot pick a
        // name a later writer serves.
        let current = self
            .cluster
            .copies(&job.set_id)
            .await
            .context("snapshot current")?
            .into_iter()
            .find(|copy| copy.node_id == self.node_id)
            .map(|copy| copy.database)
            .context("snapshot copy")?;
        let built = built_database(&job.set_database, &self.node_id, &current, job.writer_fence);
        let conn = self.cluster.maint_conn(&self.node_id, &self.url).await?;
        sweep_built(
            &conn,
            &self.namespace,
            &job.set_database,
            &self.node_id,
            &current,
            job.writer_fence,
        )
        .await;
        let ns = crate::guard::quote_ident(&self.namespace)?;
        let built_ident = crate::guard::quote_ident(&built)?;
        let import_user = crate::guard::quote_ident(&self.cluster.config().import_user)?;
        let import_pass = crate::link::string_literal(self.cluster.config().import_password());
        crate::link::exec(
            &conn,
            &format!(
                "USE NS {ns}; DEFINE USER IF NOT EXISTS {import_user} ON NAMESPACE PASSWORD {import_pass} ROLES OWNER; REMOVE DATABASE IF EXISTS {built_ident}; DEFINE DATABASE {built_ident};"
            ),
        )
        .await
        .context("snapshot recreate")?;
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::Empty, &job.stopped)
            .await
            .then_some(())
            .context("writer stopped")?;
        if let Err(err) = crate::http::import(
            self.cluster.config(),
            &self.url,
            &self.namespace,
            &built,
            dump,
        )
        .await
        {
            let _ = drop_database(&conn, &self.namespace, &built).await;
            return Err(err).context("snapshot import");
        }
        if let Err(err) = crate::link::raw(
            &conn,
            &self.namespace,
            &built,
            &format!(
                "UPSERT _repl:state SET applied_lsn = {l0}, applied_fence = {l0_fence}, fence = {};",
                job.writer_fence
            ),
        )
        .await
        {
            let _ = drop_database(&conn, &self.namespace, &built).await;
            return Err(err).context("snapshot position");
        }
        let switched = store::switch_copy_database(
            self.cluster.pool(),
            &job.set_id,
            &self.node_id,
            &built,
            &job.holder,
            job.writer_fence,
        )
        .await
        .context("snapshot switch")?;
        if !switched {
            let _ = drop_database(&conn, &self.namespace, &built).await;
            anyhow::bail!("fenced");
        }
        *self.database.lock().unwrap_or_else(|err| err.into_inner()) = built.clone();
        job.switched.store(true, Ordering::Release);
        #[cfg(feature = "fault")]
        self.cluster.clear_rejected_entry(&self.slot);
        if current != built {
            drop_previous_later(
                &self.cluster,
                &job.set_id,
                &self.node_id,
                &self.url,
                &self.namespace,
                &current,
            );
        }
        self.cluster
            .snapshot_hold_point(crate::cluster::SnapshotStage::State, &job.stopped)
            .await;
        Ok((l0, l0_fence))
    }
}

/// A repair the claim starts without waiting for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inherited {
    /// A shard copy that is divergent: refill it from the commit set.
    Refill,
    /// A copy of any other set that is divergent: snapshot it from the reference.
    Rebuild,
    /// A copy a previous writer left `refused`: the refusal ladder again (M2).
    Refused,
    /// A copy `failed` for another engine version: repaired once the versions
    /// match again, after a rolling upgrade (review L3, D15).
    VersionRecheck,
    /// A copy `failed` for refusing the same body again after a rebuild:
    /// rebuilt once the versions match again, or in place when placement
    /// finds no other node for a copy (scale-audit M8).
    RefusedAgain,
}

/// First wait after a failed repair attempt. Doubles each time.
const FIRST_REPAIR_RETRY: Duration = Duration::from_secs(1);
/// Longest wait between repair attempts of one copy that keeps failing.
const REPAIR_RETRY_MAX: Duration = Duration::from_secs(30);

/// Run a repair once, then again with a backoff (1 s, doubling to 30 s, as
/// `fill_in_background` fills a copy) while the copy stays in the state the
/// repair is for: `refused` for the ladder, `failed` for a rebuild or a
/// refill. A transient failure (the reference unreachable, an export
/// refused) no longer leaves the copy for the next claim (scale-audit M8).
/// The loop ends when the writer stops, when the copy left that state
/// (`lagging`, `in_sync`, or `failed` by the ladder's own verdict), when the
/// copy is a survivor, or when a shard refill has no layout hook yet. The
/// claim's version checks run once. One loop per copy: a repair asked for
/// again meanwhile is a no-op.
fn spawn_repair(mover: Mover, set_id: String, node: String, kind: Inherited) {
    {
        let mut running = mover.repairs.lock().unwrap_or_else(|err| err.into_inner());
        if !running.insert((set_id.clone(), node.clone())) {
            return;
        }
    }
    tokio::spawn(async move {
        let _running = RunningRepair {
            mover: mover.clone(),
            key: (set_id.clone(), node.clone()),
        };
        let mut wait = FIRST_REPAIR_RETRY;
        loop {
            let result = match kind {
                Inherited::Refill => mover.refill_shard(&set_id, &node).await,
                Inherited::Rebuild => mover.rebuild(&set_id, &node).await,
                Inherited::Refused => mover.repair_refused(&set_id, &node).await,
                Inherited::VersionRecheck | Inherited::RefusedAgain => {
                    mover.recheck_version(&set_id, &node).await
                }
            };
            if let Err(err) = result {
                eprintln!("surrealastic: repair {kind:?} {set_id} {node}: {err:#}");
            }
            if matches!(kind, Inherited::VersionRecheck | Inherited::RefusedAgain) {
                return;
            }
            if !mover.repair_pending(&set_id, &node, kind).await {
                return;
            }
            tokio::time::sleep(wait).await;
            wait = grow_resend_wait(wait, REPAIR_RETRY_MAX);
        }
    });
}

/// A repair that failed once (the ladder a write ran inline) is tried again
/// with the repair loop, after a first wait (scale-audit M8).
fn retry_repair(mover: Mover, set_id: String, node: String, kind: Inherited) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_REPAIR_RETRY).await;
        spawn_repair(mover, set_id, node, kind);
    });
}

/// Marks `(set, node)` as under repair until dropped, so `spawn_repair` runs
/// once per copy.
struct RunningRepair {
    mover: Mover,
    key: (String, String),
}

impl Drop for RunningRepair {
    fn drop(&mut self) {
        self.mover
            .repairs
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.key);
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

/// Tags on this copy after the common point with `source`, the copy the
/// snapshot exports from (scale-audit M24: one choice, so the common point
/// and the exported history come from the same copy). `hole` is skipped. A
/// plain set, a catch-up that is not a rebuild, a commit set without an
/// owner, and a copy with nothing above the common point do not call the
/// owner. A common point that cannot be read fails the snapshot before
/// anything is removed: the rebuild is retried, never completed without
/// `lost`. The owner also receives the items the discarded commits named
/// (`_layout_commit` on this copy, read in the same windows; scale-audit M22,
/// D16). A set no `Layout` wrote has no such table: that read answers no
/// rows, and the tail names no item.
async fn report_lost(
    lane: &LaneCopy,
    job: &CatchUp,
    source: &crate::link::Conn,
    source_db: &str,
) -> anyhow::Result<()> {
    if !job.rebuild || !job.commit {
        return Ok(());
    }
    let Some(owner) = job.owner.clone() else {
        return Ok(());
    };
    // Every call on this copy bounded as the common point's reads are
    // (scale-audit L8): the repair runs on the write path too (`repair`), and
    // a paused copy must not hold it.
    let conn = tokio::time::timeout(
        COMMON_POINT_BOUND,
        lane.cluster.maint_conn(&lane.node_id, &lane.url),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!("the copy's socket did not answer within {COMMON_POINT_BOUND:?}")
    })??;
    let database = lane.db();
    let (applied, _) = tokio::time::timeout(
        COMMON_POINT_BOUND,
        crate::link::state_of(&conn, &lane.namespace, &database),
    )
    .await
    .map_err(|_| anyhow::anyhow!("extra tail state did not answer within {COMMON_POINT_BOUND:?}"))?
    .context("extra tail state")?;
    let batch = i64::from(lane.cluster.config().catchup_batch.max(1));
    let common = common_point_with(
        &conn,
        &database,
        applied,
        source,
        source_db,
        &lane.namespace,
        batch,
    )
    .await?;
    // Nothing above the common point: this copy holds no extra tail (a
    // `refused` copy rebuilt in place, say), and `lost` has nothing to re-run.
    if applied <= common {
        return Ok(());
    }
    // No body is selected, and only the divergent tail above `common` is paged
    // in `REPL_CATCHUP_BATCH` windows (review H3, H12). Any unreadable page
    // fails the snapshot before `lost` is called.
    let mut rows: Vec<(i64, String)> = Vec::new();
    // The items the discarded commits named, in lsn order (scale-audit M22).
    let mut items: Vec<String> = Vec::new();
    let mut from = common + 1;
    while from <= applied {
        let end = (from + batch - 1).min(applied);
        let value = tokio::time::timeout(
            COMMON_POINT_BOUND,
            crate::link::query_logged(
                &conn,
                &lane.namespace,
                &database,
                &format!("SELECT tag, <string> id AS id FROM _repl_log:{from}..={end};"),
            ),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "the extra tail's rows {from}..={end} did not answer within {COMMON_POINT_BOUND:?}"
            )
        })?
        .context("extra tail")?;
        let page = crate::layout::tags_from_log(&value)
            .with_context(|| format!("extra tail of {} on {}", job.set_id, lane.node_id))?;
        rows.extend(page);
        let commits = tokio::time::timeout(
            COMMON_POINT_BOUND,
            crate::link::query_logged(
                &conn,
                &lane.namespace,
                &database,
                &format!("SELECT items, <string> id AS id FROM _layout_commit:{from}..={end};"),
            ),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!("the extra tail's commits {from}..={end} did not answer within {COMMON_POINT_BOUND:?}")
        })?
        .context("extra tail items")?;
        items.extend(
            items_from_commits(&commits)
                .with_context(|| format!("extra tail of {} on {}", job.set_id, lane.node_id))?,
        );
        from = end + 1;
    }
    let tags: Vec<String> = rows
        .into_iter()
        .filter(|(lsn, tag)| *lsn > common && tag != HOLE_TAG && tag != BASE_TAG)
        .map(|(_, tag)| tag)
        .collect();
    owner
        .lost(&job.set_id, &tags, &items)
        .await
        .context("lost")?;
    Ok(())
}

/// The `item` of every entry of the `_layout_commit` rows a range read
/// returned (`SELECT items, <string> id AS id`), in lsn order, each commit's
/// entries in commit order: what a discarded tail named, beside its tags
/// (scale-audit M22, D16). A commit without `items` names none. `items` that
/// is not a list is an error naming the commit, never read as empty (review
/// H3). An entry without a string `item`, or with an empty one, names none.
fn items_from_commits(value: &serde_json::Value) -> anyhow::Result<Vec<String>> {
    let mut items = Vec::new();
    for row in crate::layout::log_rows(value)? {
        let lsn = crate::link::log_row_lsn(row.get("id")).unwrap_or(0);
        let entries = match row.get("items") {
            None | Some(serde_json::Value::Null) => continue,
            Some(serde_json::Value::Array(entries)) => entries,
            Some(_) => anyhow::bail!("_layout_commit:{lsn} items are not a list"),
        };
        for entry in entries {
            if let Some(item) = entry.get("item").and_then(|item| item.as_str()) {
                if !item.is_empty() {
                    items.push(item.to_string());
                }
            }
        }
    }
    Ok(items)
}

/// First pause after a failed renew. Doubles up to the renew interval.
const RENEW_RETRY: Duration = Duration::from_millis(250);

/// Keeps the lease (review M10). A renew that fails with an error is retried:
/// one Postgres error, a restart, or a failover does not stop the writer.
/// While the lease is past its expiry, writes are refused (`lease expired`).
/// A renew that succeeds after the expiry, with nobody else holding the lease
/// in between, keeps this fence: no other writer can have written, and every
/// copy still holds this fence, so the writer resumes. The writer stops only
/// when another holder has the lease, or had it in between.
fn spawn_renew(
    cluster: Cluster,
    lease: String,
    holder: String,
    fence: i64,
    lease_until: Arc<Mutex<Instant>>,
    stopped: Arc<AtomicBool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let interval = cluster.config().renew;
        let mut wait = interval;
        let mut failing = false;
        loop {
            tokio::time::sleep(wait).await;
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            match renew_lease(&cluster, &lease, &holder, fence, &lease_until).await {
                Ok(true) => {
                    if failing {
                        eprintln!("surrealastic: renew {lease}: renewed again");
                        failing = false;
                    }
                    wait = interval;
                }
                Ok(false) => {
                    stopped.store(true, Ordering::Relaxed);
                    break;
                }
                Err(err) => {
                    if !failing {
                        eprintln!("surrealastic: renew {lease}: {err:#} (retrying)");
                        wait = RENEW_RETRY.min(interval);
                        failing = true;
                    } else {
                        wait = (wait * 2).min(interval);
                    }
                }
            }
        }
    })
}

/// One renew. `Ok(true)` while this holder keeps `fence`. `Ok(false)` when
/// the lease is lost: another holder has it, or had it in between (the claim
/// came back with a newer fence, which is given back at once). `Err` is a
/// failed renew to retry.
async fn renew_lease(
    cluster: &Cluster,
    lease: &str,
    holder: &str,
    fence: i64,
    lease_until: &Mutex<Instant>,
) -> anyhow::Result<bool> {
    #[cfg(feature = "fault")]
    if cluster.take_renew_failure() {
        anyhow::bail!("injected renew failure");
    }
    let lease_dur = cluster.config().lease;
    let started = Instant::now();
    match store::claim_lease(cluster.pool(), lease, holder, lease_dur.as_secs_f64()).await? {
        Some((held, _)) if held == fence => {
            *lease_until.lock().await = started + lease_dur;
            Ok(true)
        }
        Some((other, _)) => {
            if let Err(err) = store::release_lease(cluster.pool(), lease, holder, other).await {
                eprintln!("surrealastic: release {lease}: {err:#}");
            }
            Ok(false)
        }
        None => Ok(false),
    }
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
    commit: bool,
    trim_log: bool,
    head: i64,
    trimmed: i64,
    commit_trimmed: i64,
    floor: i64,
    /// Node, url, and the database that copy serves.
    copies: Vec<(String, String, String)>,
}

/// Which log-size limit (if any) a set has passed: entries (`REPL_LOG_ALERT`)
/// or bytes (`REPL_LOG_ALERT_BYTES`), whichever comes first. `0` disables a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogAlert {
    Entries { entries: i64, limit: i64 },
    Bytes { bytes: u64, limit: u64 },
}

fn log_size_alert(entries: i64, bytes: u64, entry_limit: i64, byte_limit: u64) -> Option<LogAlert> {
    if byte_limit > 0 && bytes > byte_limit {
        return Some(LogAlert::Bytes {
            bytes,
            limit: byte_limit,
        });
    }
    if entry_limit > 0 && entries > entry_limit {
        return Some(LogAlert::Entries {
            entries,
            limit: entry_limit,
        });
    }
    None
}

/// Parse the row count and byte sum from `measure_log_size`'s SurrealQL reply:
/// either `[{"n": ..., "bytes": ...}]` for `_repl_log` alone or
/// `{"log": [...], "commit": [...]}` for a commit set.
fn parse_log_size(value: &serde_json::Value) -> (i64, u64) {
    fn from_group(group: &serde_json::Value) -> (i64, u64) {
        let Some(row) = group.as_array().and_then(|rows| rows.first()) else {
            return (0, 0);
        };
        let n = row.get("n").and_then(|v| v.as_i64()).unwrap_or(0);
        let bytes = row
            .get("bytes")
            .and_then(|v| v.as_u64().or_else(|| v.as_i64().map(|b| b.max(0) as u64)))
            .unwrap_or(0);
        (n, bytes)
    }
    if let Some(obj) = value.as_object() {
        let (ln, lb) = obj.get("log").map(from_group).unwrap_or((0, 0));
        let (cn, cb) = obj.get("commit").map(from_group).unwrap_or((0, 0));
        return (ln.saturating_add(cn), lb.saturating_add(cb));
    }
    from_group(value)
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

/// Maximum number of tables `verify_rows` or `schema_info` will inspect from a
/// single peer `INFO FOR DB;` response (review H4).
const MAX_INFO_TABLES: usize = 256;

/// Bare SurrealQL identifier (`^[A-Za-z_][A-Za-z0-9_]*$`). Peer-returned table
/// names from `INFO FOR DB` must match this allowlist before being spliced
/// into maintenance SQL (review H4).
fn is_bare_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Extract, allowlist, sort, and cap table names from an `INFO FOR DB;` JSON
/// object. Returns `(tables, skipped_non_bare, truncated)`.
fn filter_info_tables(
    info: &serde_json::Value,
    exclude_internal: bool,
    cap: usize,
) -> (Vec<String>, usize, usize) {
    let mut tables = Vec::new();
    let mut skipped = 0usize;
    if let Some(map) = info.get("tables").and_then(|value| value.as_object()) {
        for table in map.keys() {
            if exclude_internal && (table.starts_with("_repl") || table == "_layout_commit") {
                continue;
            }
            if !is_bare_ident(table) {
                skipped += 1;
                continue;
            }
            tables.push(table.clone());
        }
    }
    tables.sort();
    let truncated = tables.len().saturating_sub(cap);
    tables.truncate(cap);
    (tables, skipped, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_common_point_survives_a_trimmed_log() {
        let log = |rows: &[(i64, i64)]| rows.iter().copied().collect::<BTreeMap<i64, i64>>();
        // Untrimmed, as before: agree through 3, part at 4.
        let a = log(&[(1, 1), (2, 1), (3, 1), (4, 1)]);
        let b = log(&[(1, 1), (2, 1), (3, 1), (4, 2)]);
        assert_eq!(common_point(&a, &b, 4), Some(3));
        // Part at lsn 1.
        assert_eq!(common_point(&log(&[(1, 1)]), &log(&[(1, 2)]), 1), Some(0));
        // Both trimmed through 800, part at 1001: the point is 1000, not 0.
        let a = log(&[(801, 3), (1000, 3), (1001, 3)]);
        let b = log(&[(801, 3), (1000, 3), (1001, 4)]);
        assert_eq!(common_point(&a, &b, 1001), Some(1000));
        // Trimmed differently: only the overlap counts.
        let a = log(&[(900, 3), (1000, 3)]);
        let b = log(&[(950, 3), (1000, 3)]);
        assert_eq!(common_point(&a, &b, 1000), Some(1000));
        // Shared rows that all disagree: below the lowest of them.
        let a = log(&[(900, 3), (901, 3)]);
        let b = log(&[(900, 4), (901, 4)]);
        assert_eq!(common_point(&a, &b, 901), Some(899));
        // No shared row: unknown.
        assert_eq!(common_point(&log(&[(10, 1)]), &log(&[(20, 1)]), 20), None);
        assert_eq!(common_point(&log(&[]), &log(&[]), 0), Some(0));
    }

    #[test]
    fn layout_commit_keeps_the_queue_after_the_lowest_cursor() {
        // Graph copies applied 100; the slowest shard is at 40: keep 41.. .
        assert_eq!(layout_commit_through(100, Some(40), 0, None), 40);
        // A shard cursor is unknown: keep everything the limits allow.
        assert_eq!(layout_commit_through(100, None, 0, None), 0);
        assert_eq!(layout_commit_through(100, None, 30, None), 30);
        // A limit has passed the slowest shard: the row goes, the shard refills.
        assert_eq!(layout_commit_through(100, Some(40), 70, None), 70);
        // Never past what the graph copies applied.
        assert_eq!(layout_commit_through(50, Some(80), 0, None), 50);
        // A running refill or replay pins its tail.
        assert_eq!(layout_commit_through(100, Some(40), 70, Some(35)), 35);
    }

    #[test]
    fn a_live_pin_holds_retention_below_it() {
        let now = Instant::now();
        let age = Duration::from_secs(600);
        assert_eq!(pinned_limit(&[], age), None);
        assert_eq!(pinned_limit(&[(1, 11, now), (2, 7, now)], age), Some(6));
        let old = now.checked_sub(Duration::from_secs(700)).unwrap();
        assert_eq!(
            pinned_limit(&[(1, 3, old), (2, 9, now)], age),
            Some(8),
            "a stuck job's pin"
        );
        assert_eq!(pinned_limit(&[(1, 3, old)], age), None);
    }

    #[test]
    fn built_names_carry_the_fence() {
        assert_eq!(built_database("s1", "n1", "s1", 7), "s1__n1__f7");
        assert_eq!(built_database("s1", "n1", "s1__n1", 7), "s1__n1__f7");
        assert_eq!(built_database("s1", "n1", "s1__n1__f7", 7), "s1__n1__f7b");
        assert_eq!(built_database("s1", "n1", "s1__n1__f7b", 7), "s1__n1__f7");
        assert_eq!(built_database("s1", "n1", "s1__n1__f7b", 8), "s1__n1__f8");
    }

    #[test]
    fn built_fence_reads_only_this_copys_names() {
        assert_eq!(built_fence("s1", "n1", "s1"), Some(0));
        assert_eq!(built_fence("s1", "n1", "s1__n1"), Some(0));
        assert_eq!(built_fence("s1", "n1", "s1__n1__f12"), Some(12));
        assert_eq!(built_fence("s1", "n1", "s1__n1__f12b"), Some(12));
        assert_eq!(built_fence("s1", "n1", "s1__n2__f12"), None);
        assert_eq!(built_fence("s1", "n1", "s10"), None);
        assert_eq!(built_fence("s1", "n1", "s1__n10__f3"), None);
        assert_eq!(built_fence("s1", "n1", "s1__n1__fx"), None);
        assert_eq!(built_fence("s1", "n1", "s1__n1__f"), None);
        assert_eq!(built_fence("s1", "n1", "s1__n1__f3c"), None);
    }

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
                database: "db".into(),
                applied: 4,
                applied_fence: 1,
                pg_state: "in_sync".into(),
                row: true,
            },
            Seen {
                node: "b".into(),
                url: String::new(),
                database: "db".into(),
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
        // D15 (review C2): a `joining` copy has never been part of an ack
        // quorum. It elects nothing and does not count as "another answer":
        // the populated copy is the reference even when Postgres calls it
        // `lagging` (the monitor marked its node `down`).
        let scale_up = vec![
            Seen {
                node: "a".into(),
                applied: 500,
                applied_fence: 1,
                pg_state: "lagging".into(),
                row: true,
                ..read[0].clone()
            },
            Seen {
                node: "b".into(),
                applied: 0,
                applied_fence: 0,
                pg_state: "joining".into(),
                row: false,
                ..read[1].clone()
            },
            Seen {
                node: "c".into(),
                applied: 0,
                applied_fence: 0,
                pg_state: "joining".into(),
                row: false,
                ..read[1].clone()
            },
        ];
        assert_eq!(
            reference_of(2, 3, &scale_up, false).unwrap().node,
            "a",
            "two joining copies outvoted the copy that holds the history"
        );
        assert_eq!(reference_of(2, 1, &scale_up, false).unwrap().node, "a");
        let only_joining = vec![scale_up[1].clone(), scale_up[2].clone()];
        assert!(
            reference_of(2, 3, &only_joining, false).is_none(),
            "a joining copy became the reference"
        );
        // A copy that holds a `_repl:state` row wins over one that has none,
        // whatever the order of the read set.
        let wiped_first = vec![
            Seen {
                node: "a".into(),
                applied: 0,
                applied_fence: 0,
                pg_state: "in_sync".into(),
                row: false,
                ..read[0].clone()
            },
            Seen {
                node: "b".into(),
                applied: 0,
                applied_fence: 0,
                pg_state: "in_sync".into(),
                row: true,
                ..read[1].clone()
            },
        ];
        let wiped_last = vec![wiped_first[1].clone(), wiped_first[0].clone()];
        for read in [&wiped_first, &wiped_last] {
            assert_eq!(
                reference_of(2, 2, read, false).unwrap().node,
                "b",
                "an empty copy was elected over one that holds a row"
            );
        }
    }

    /// D15 (review C2): on an `ack` > 1 set a majority read set counts only
    /// copies that hold a `_repl:state` row. An empty copy counts only when
    /// every member answered empty (a new set, or all copies wiped).
    #[test]
    fn an_empty_copy_counts_only_when_every_member_is_empty() {
        let seen = |node: &str, applied: i64, pg_state: &str, row: bool| Seen {
            node: node.into(),
            url: String::new(),
            database: "db".into(),
            applied,
            applied_fence: 1,
            pg_state: pg_state.into(),
            row,
        };
        let a = seen("a", 0, "in_sync", false);
        let b = seen("b", 0, "in_sync", false);
        let c = seen("c", 0, "in_sync", false);
        // Two wiped copies and a third that has not answered: no quorum. One
        // row-holding copy is not a quorum either (the operator lowers
        // `copies` or restores a copy).
        assert!(
            !quorum_reached(2, 3, &[&a, &b]),
            "two empty copies formed the quorum"
        );
        let survivor = seen("c", 5, "in_sync", true);
        assert!(
            !quorum_reached(2, 3, &[&a, &b, &survivor]),
            "one row-holding copy formed a majority of two"
        );
        // Every member empty: the set restarts at 0, as today.
        assert!(quorum_reached(2, 3, &[&a, &b, &c]));
        // Two populated copies of three: the quorum, the third silent or empty.
        let populated = seen("a", 9, "in_sync", true);
        let behind = seen("b", 4, "in_sync", true);
        assert!(quorum_reached(2, 3, &[&populated, &behind, &c]));
        assert!(quorum_reached(2, 3, &[&populated, &behind]));
        // A `joining` copy is not passed in (`fence_read_set` hands the
        // member answers only): one populated copy alone is the quorum of a
        // set raised from one copy to three mid-join.
        assert!(quorum_reached(1, 1, &[&populated]));
        // A `lagging` copy that holds a row counts (recover-5 H3). So does a
        // `failed` one: its position overlaps the acked pairs, and the claim
        // repairs it; it is just never the reference.
        let lagging = seen("b", 6, "lagging", true);
        assert!(quorum_reached(2, 3, &[&populated, &lagging]));
        let failed = seen("b", 6, "failed", true);
        assert!(quorum_reached(2, 3, &[&populated, &failed]));
    }

    /// scale-audit M25: a rederive of the head on an `ack` > 1 set needs the
    /// answers a claim needs. One copy alone, holding an unacknowledged tip
    /// while the two that acked are unreachable, is no quorum; a `joining`,
    /// `refused` or `failed` copy is no answer; an empty copy counts only when
    /// every member answered empty (D15). `ack` 1 needs one answer.
    #[test]
    fn a_rederive_of_the_head_needs_a_quorum_of_member_answers() {
        let seen = |node: &str, applied: i64, pg_state: &str, row: bool| Seen {
            node: node.into(),
            url: String::new(),
            database: "db".into(),
            applied,
            applied_fence: 0,
            pg_state: pg_state.into(),
            row,
        };
        let acked = seen("a", 10, "in_sync", true);
        let unacked = seen("g", 11, "in_sync", true);
        let three = |read: &[Seen]| rederive_has_quorum(2, 3, 3, read);
        let two = |read: &[Seen]| rederive_has_quorum(2, 2, 2, read);
        let one = |read: &[Seen]| rederive_has_quorum(1, 2, 2, read);
        // The Flow: nodes 0 and 4 unreachable, only node 5 answers.
        assert!(
            !three(std::slice::from_ref(&unacked)),
            "one copy's unacknowledged tip moved the head"
        );
        assert!(!three(&[]), "no answer is no quorum");
        // Two members answer, one of them `lagging`: the quorum (its position
        // overlaps the acked pairs, recover-5 H3).
        let lagging = seen("g", 11, "lagging", true);
        assert!(three(&[acked.clone(), lagging.clone()]));
        assert!(three(&[acked.clone(), unacked.clone()]));
        // A `joining`, `refused` or `failed` copy is no second answer.
        for state in ["joining", "refused", "failed"] {
            assert!(
                !three(&[acked.clone(), seen("g", 11, state, true)]),
                "{state} counted as an answer"
            );
        }
        assert!(three(&[
            acked.clone(),
            seen("g", 11, "refused", true),
            seen("b", 10, "in_sync", true)
        ]));
        // D15: an empty copy is no answer while a member is silent, and the
        // quorum when every member answered empty.
        let wiped = seen("a", 0, "in_sync", false);
        assert!(!three(&[wiped.clone(), unacked.clone()]));
        assert!(!three(&[wiped.clone(), seen("b", 0, "in_sync", false)]));
        assert!(three(&[
            wiped.clone(),
            seen("b", 0, "in_sync", false),
            seen("g", 0, "in_sync", false)
        ]));
        // `read_set_need` over the set's copies: two copies, `ack` 2, need one.
        assert!(two(std::slice::from_ref(&unacked)));
        assert!(!two(&[]));
        // `ack` 1: a live write may have committed on only one copy, so one
        // answer is enough, a `lagging` one too; a `joining` one is none.
        assert!(one(&[lagging]));
        assert!(!one(&[seen("g", 0, "joining", false)]));
        assert!(!one(&[]));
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
        let trimmed = BTreeMap::from([(3, 1), (4, 2)]);
        assert!(
            same_log_prefix(&trimmed, &prefix, 3),
            "a trimmed reference still holds the behind copy's tip"
        );
        let past = BTreeMap::from([(4, 2)]);
        assert!(
            !same_log_prefix(&past, &prefix, 3),
            "a reference that lost the tip is not a prefix"
        );
        let checkpoint = BTreeMap::from([(3, 1)]);
        assert!(
            same_log_prefix(&reference, &checkpoint, 3),
            "a refill checkpoint at the tip is a prefix of the reference"
        );
        let other_fence = BTreeMap::from([(3, 9)]);
        assert!(
            !same_log_prefix(&reference, &other_fence, 3),
            "a different fence at the tip is not a prefix"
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
            trimmed: 0,
            commit_trimmed: 0,
            log_alerted: false,
            occupied: BTreeMap::new(),
            unsettled: BTreeSet::from([lsn]),
            copies: HashMap::new(),
            unseen: HashSet::new(),
            unseen_since: Instant::now(),
            schema: Vec::new(),
            shard: false,
            commit: false,
            rederive: false,
            quorum_pending: false,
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

    /// A catch-up that finds its copy above the head records where the copy
    /// is and rederives the head from the copies. It never raises the copy to
    /// the job's `to`: that made a copy holding a rolled-back body `in_sync`
    /// at an lsn the writer then issued again (C1).
    #[test]
    fn finish_does_not_promote_a_copy_above_to() {
        let source = include_str!("writer.rs");
        let finish = source
            .split("async fn finish(")
            .nth(1)
            .expect("finish")
            .split("\n    async fn ")
            .next()
            .unwrap();
        assert!(
            !finish.contains("reached.max(to)"),
            "finish must not raise a copy to `to`"
        );
        assert!(
            finish.contains("rederive_head_boxed(set_id)"),
            "finish must rederive the head from a copy found above it"
        );
    }

    /// A timeout in `send` bounds the query after `conn.gate` is acquired
    /// (H10, D4), dropping the query future on timeout and disconnecting the
    /// live socket so the entry cannot commit after the lane moved on (C1).
    #[test]
    fn a_timed_out_apply_is_aborted() {
        let link = include_str!("link.rs");
        let apply = link
            .split("pub(crate) async fn apply_past_the_gate(")
            .nth(1)
            .expect("apply_past_the_gate")
            .split("\nfn ")
            .next()
            .unwrap();
        let gate = apply.find("conn.gate.lock().await").expect("gate lock");
        let timeout = apply
            .find("tokio::time::timeout(limit, query)")
            .expect("post-gate query timeout");
        assert!(gate < timeout, "timeout must start after gate: {apply}");
        let writer = include_str!("writer.rs");
        let send = writer
            .split("async fn send(")
            .nth(1)
            .expect("send")
            .split("\n    async fn ")
            .next()
            .unwrap();
        assert!(
            send.contains("self.cluster.disconnect(&self.node_id).await"),
            "send must disconnect on post-send transport timeout: {send}"
        );
    }

    /// scale.md "when a write does not reach ack". A miss whose send left a
    /// socket is an unknown outcome: the lsn stays occupied and the same body
    /// is resent. A miss that never reached the copy is not: with nothing else
    /// that can hold the entry, the head moves back and the call fails.
    #[test]
    fn only_a_send_that_left_the_socket_is_an_unknown_outcome() {
        assert_eq!(nobody_committed(0, 2, 0, 1, false), Nobody::Unknown);
        assert_eq!(nobody_committed(0, 2, 0, 2, false), Nobody::Unknown);
        assert_eq!(
            nobody_committed(1, 1, 0, 1, false),
            Nobody::Unknown,
            "a rejection beside an unanswered send"
        );
        // Stopped or paused copies, a lane that closed: nothing was written.
        assert_eq!(nobody_committed(0, 2, 0, 0, false), Nobody::NotSent);
        assert_eq!(
            nobody_committed(1, 1, 0, 0, false),
            Nobody::NotSent,
            "a rejection beside a copy that was not reached"
        );
        // Every copy is behind, and nothing is pending to fill it.
        assert_eq!(nobody_committed(0, 2, 2, 0, false), Nobody::NotSent);
        // Behind an earlier lsn that is still unsettled: its write fills it.
        assert_eq!(nobody_committed(0, 2, 2, 0, true), Nobody::Unknown);
        assert_eq!(
            nobody_committed(2, 0, 0, 0, false),
            Nobody::Rejected,
            "every copy rejected the body"
        );
        assert_eq!(
            nobody_committed(0, 0, 0, 0, false),
            Nobody::NotSent,
            "only divergent replies"
        );
    }

    /// A send that never reached its copy is still a transport error for
    /// every other decision, and says so for this one.
    #[test]
    fn a_send_that_never_reached_the_copy_is_marked() {
        for what in ["connection reset (fault)", "timed out"] {
            let err = unreached(what);
            assert!(!left_the_socket(&err), "{what}");
            assert!(
                transport(&anyhow::Error::new(err)),
                "{what} must still be a transport error"
            );
        }
        for what in ["timed out", "connection reset (fault, after apply)"] {
            assert!(
                left_the_socket(&SendError::Transport(anyhow::anyhow!(what))),
                "{what}"
            );
        }
        assert!(!left_the_socket(&SendError::Resource(anyhow::anyhow!(
            "no space left on device"
        ))));
        assert!(!left_the_socket(&SendError::Body(anyhow::anyhow!(
            "the copy rejected the body"
        ))));
        assert_eq!(
            unreached("timed out").to_string(),
            "timed out: the copy was not reached"
        );
    }

    /// scale.md, write path step 4 and "when a write does not reach ack". The
    /// caller of a shard set's write is the pump and is not held: when the
    /// very body it sends occupies an lsn (a settle resends it), the write
    /// returns at once and the commit stays queued. Any other body waits at
    /// the gate, and a job's write of the same body waits too (D1).
    #[test]
    fn only_a_shard_write_of_the_occupied_body_returns_at_once() {
        let occupied = BTreeMap::from([(4, "body-a".to_string()), (6, "body-b".to_string())]);
        assert_eq!(
            resent_elsewhere(&occupied, "body-a", true),
            Some(4),
            "the pump re-sending the commit a settle resends"
        );
        assert_eq!(
            resent_elsewhere(&occupied, "body-b", true),
            Some(6),
            "the second of two occupied lsns"
        );
        assert_eq!(
            resent_elsewhere(&occupied, "body-c", true),
            None,
            "another body of the shard waits for the settle"
        );
        assert_eq!(
            resent_elsewhere(&occupied, "body-a", false),
            None,
            "a job's write of the same body waits for the settle"
        );
        assert_eq!(resent_elsewhere(&BTreeMap::new(), "body-a", true), None);
    }

    #[test]
    fn timeout_error_classification() {
        assert!(is_timeout(&SendError::Transport(anyhow::anyhow!(
            "timed out"
        ))));
        assert!(is_timeout(&unreached("timed out")));
        assert!(is_timeout(&SendError::Resource(anyhow::anyhow!(
            "query timeout"
        ))));
        assert!(!is_timeout(&SendError::Transport(anyhow::anyhow!(
            "connection reset"
        ))));
        assert!(!is_timeout(&SendError::Body(anyhow::anyhow!("timed out"))));
    }

    /// The shard write hands the settle to its task and returns before the
    /// task is awaited; a job's write awaits it.
    #[test]
    fn a_shard_write_is_not_held_for_the_settle() {
        let source = include_str!("writer.rs");
        let write = source
            .split("pub async fn write(")
            .nth(1)
            .expect("write")
            .split("\n    async fn ")
            .next()
            .unwrap();
        let spawn = write
            .find(".settle_short(&set_id")
            .expect("the settle task");
        let shard = write
            .find("if shard {\n            anyhow::bail!(")
            .expect("a shard set returns the error at once");
        let awaited = write
            .find("settled\n            .await")
            .expect("a job's write awaits the settle");
        assert!(spawn < shard && shard < awaited, "{write}");
        assert!(
            write.contains("set.occupied.insert(entry.lsn, digest);"),
            "an occupied lsn must carry its body's digest"
        );
        let gate = write
            .find("resent_elsewhere(&set.occupied, &digest, set.shard)")
            .expect("the gate returns at once for the occupied body");
        let waits = write.find("wait.await;").expect("the gate waits");
        assert!(gate < waits);
    }

    #[test]
    fn effective_ack_clamps_degenerate_values() {
        assert_eq!(effective_ack(0, 1), 1);
        assert_eq!(effective_ack(-5, 3), 1);
        assert_eq!(effective_ack(5, 3), 3);
        assert_eq!(effective_ack(0, 0), 1);
        assert_eq!(effective_ack(2, 3), 2);
    }

    #[test]
    fn info_tables_allowlist_and_cap() {
        assert!(is_bare_ident("item"));
        assert!(is_bare_ident("_layout_rids"));
        assert!(is_bare_ident("A1_b2"));
        assert!(!is_bare_ident(""));
        assert!(!is_bare_ident("1item"));
        assert!(!is_bare_ident("item; DELETE _repl:state"));
        assert!(!is_bare_ident(
            "_layout_rids⟩ GROUP ALL; DELETE _repl:state; SELECT * FROM ⟨_layout_rids"
        ));
        assert!(!is_bare_ident("a-b"));
        assert!(!is_bare_ident("a b"));

        let info = serde_json::json!({
            "tables": {
                "item": "DEFINE TABLE item",
                "zeta": "DEFINE TABLE zeta",
                "alpha": "DEFINE TABLE alpha",
                "_repl_log": "DEFINE TABLE _repl_log",
                "_layout_commit": "DEFINE TABLE _layout_commit",
                "_layout_rids⟩ GROUP ALL; DELETE _repl:state; SELECT * FROM ⟨_layout_rids": "DEFINE TABLE x",
                "bad name": "DEFINE TABLE y",
            }
        });
        let (tables, skipped, truncated) = filter_info_tables(&info, true, 2);
        assert_eq!(tables, vec!["alpha".to_string(), "item".to_string()]);
        assert_eq!(skipped, 2);
        assert_eq!(truncated, 1);

        let (schema_tables, schema_skipped, schema_truncated) =
            filter_info_tables(&info, false, 10);
        assert_eq!(
            schema_tables,
            vec![
                "_layout_commit".to_string(),
                "_repl_log".to_string(),
                "alpha".to_string(),
                "item".to_string(),
                "zeta".to_string(),
            ]
        );
        assert_eq!(schema_skipped, 2);
        assert_eq!(schema_truncated, 0);
    }

    #[test]
    fn log_size_alert_thresholds() {
        assert_eq!(log_size_alert(10, 100, 0, 0), None);
        assert_eq!(log_size_alert(10, 100, 10, 100), None);
        assert_eq!(
            log_size_alert(11, 100, 10, 100),
            Some(LogAlert::Entries {
                entries: 11,
                limit: 10,
            })
        );
        assert_eq!(
            log_size_alert(10, 101, 10, 100),
            Some(LogAlert::Bytes {
                bytes: 101,
                limit: 100,
            })
        );
        assert_eq!(
            log_size_alert(5, 200, 0, 100),
            Some(LogAlert::Bytes {
                bytes: 200,
                limit: 100,
            })
        );
    }

    #[test]
    fn parse_log_size_shapes() {
        assert_eq!(parse_log_size(&serde_json::json!([])), (0, 0));
        assert_eq!(
            parse_log_size(&serde_json::json!([{"n": 4, "bytes": 512}])),
            (4, 512)
        );
        assert_eq!(
            parse_log_size(&serde_json::json!({
                "log": [{"n": 20, "bytes": 4000}],
                "commit": [{"n": 1, "bytes": 250}]
            })),
            (21, 4250)
        );
        assert_eq!(
            parse_log_size(&serde_json::json!({
                "log": [{"n": 3, "bytes": null}],
                "commit": []
            })),
            (3, 0)
        );
    }

    #[test]
    fn byte_windows_pages_large_entries_by_bytes() {
        let sizes: Vec<(i64, u64)> = (1..=20).map(|i| (i, 3_900_000)).collect();
        assert_eq!(
            byte_windows(&sizes, 1, 16 * 1024 * 1024),
            vec![(1, 4), (5, 8), (9, 12), (13, 16), (17, 20)]
        );
    }

    #[test]
    fn byte_windows_advances_single_oversized_entry() {
        let sizes = vec![(1, 4 * 1024 * 1024), (2, 4 * 1024 * 1024)];
        assert_eq!(byte_windows(&sizes, 1, 1024 * 1024), vec![(1, 1), (2, 2)]);
    }

    #[test]
    fn byte_windows_keeps_small_batches_together() {
        let sizes: Vec<(i64, u64)> = (2..=501).map(|i| (i, 100)).collect();
        assert_eq!(byte_windows(&sizes, 2, 16 * 1024 * 1024), vec![(2, 501)]);
    }

    #[test]
    fn byte_windows_reports_missing_and_stops_at_gap() {
        let sizes = vec![(1, 100), (2, 100), (5, 100)];
        assert_eq!(byte_windows(&sizes, 1, 16 * 1024 * 1024), vec![(1, 2)]);
        assert!(byte_windows(&sizes, 3, 16 * 1024 * 1024).is_empty());
        assert!(byte_windows(&[], 1, 16 * 1024 * 1024).is_empty());
    }

    #[test]
    fn take_log_rows_rev_pops_ascending_lsn_and_rejects_non_rows() {
        let mut rows = take_log_rows_rev(serde_json::json!([
            {"id": "_repl_log:3"},
            {"id": "_repl_log:1"},
            {"id": "_repl_log:2"}
        ]))
        .unwrap();
        let mut ids = Vec::new();
        while let Some(row) = rows.pop() {
            ids.push(row["id"].as_str().unwrap().to_string());
        }
        assert_eq!(ids, vec!["_repl_log:1", "_repl_log:2", "_repl_log:3"]);
        assert!(take_log_rows_rev(serde_json::json!("not rows")).is_err());
    }

    /// scale-audit M22: the items a discarded tail named come from its
    /// `_layout_commit` rows in lsn order, a repeat kept, an empty `item` and
    /// a commit without `items` naming none; a reply that is not rows, or
    /// `items` that is not a list, is an error, never an empty tail.
    #[test]
    fn lost_items_come_from_the_layout_commits_in_lsn_order() {
        let read = serde_json::json!([
            {
                "id": "_layout_commit:8",
                "items": [
                    {"key": 3, "item": "doc-c", "tag": "job", "rids": [], "delete": true},
                    {"key": 4, "item": "", "tag": "job", "rids": [], "delete": false}
                ],
                "fence": 0
            },
            {
                "id": "_layout_commit:7",
                "items": [
                    {"key": 1, "item": "doc-a", "tag": "job", "rids": [], "delete": false},
                    {"key": 2, "item": "doc-a", "tag": "job", "rids": [], "delete": false}
                ],
                "fence": 0
            },
            {"id": "_layout_commit:9"}
        ]);
        assert_eq!(
            items_from_commits(&read).unwrap(),
            vec![
                "doc-a".to_string(),
                "doc-a".to_string(),
                "doc-c".to_string()
            ]
        );
        let none = Vec::<String>::new();
        assert_eq!(items_from_commits(&serde_json::json!([])).unwrap(), none);
        assert_eq!(items_from_commits(&serde_json::Value::Null).unwrap(), none);
        assert!(items_from_commits(&serde_json::json!("not rows")).is_err());
        let bad = serde_json::json!([{"id": "_layout_commit:7", "items": "doc-a"}]);
        let err = items_from_commits(&bad).expect_err("items that is not a list");
        assert!(
            format!("{err:#}").contains("_layout_commit:7 items are not a list"),
            "{err:#}"
        );
    }
}

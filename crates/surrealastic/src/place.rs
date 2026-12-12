//! Rendezvous placement. `down` nodes stay members. `draining` and `removed`
//! nodes do not.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use xxhash_rust::xxh3::xxh3_64;

/// Node membership for one pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub node_id: String,
    pub zone: String,
    pub weight: i32,
    pub state: NodeState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    Up,
    Suspect,
    Down,
    Draining,
    /// Final (step 12). Not a member. The row stays so the id is not reused.
    Removed,
}

impl NodeState {
    /// The `repl_node.state` text. Unknown text is `Down`: it is kept as a
    /// member, and nothing is placed on it.
    pub fn parse(state: &str) -> Self {
        match state {
            "up" => NodeState::Up,
            "suspect" => NodeState::Suspect,
            "draining" => NodeState::Draining,
            "removed" => NodeState::Removed,
            _ => NodeState::Down,
        }
    }

    fn member(self) -> bool {
        !matches!(self, NodeState::Draining | NodeState::Removed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Green,
    Yellow,
    Red,
}

/// Homes for `set_id`. At most `copies`, one per zone, highest score first.
/// Fewer zones than `copies` returns fewer homes.
pub fn homes(set_id: &str, copies: u32, members: &[Member]) -> Vec<String> {
    let ranked = ranking(set_id, members);
    homes_from_ranking(copies, &ranked)
}

/// Derive at most `copies` homes (one per zone) from a pre-computed `ranking`.
pub fn homes_from_ranking(copies: u32, ranked: &[&Member]) -> Vec<String> {
    let mut chosen: Vec<String> = Vec::new();
    let mut zones: Vec<&str> = Vec::new();
    for member in ranked {
        if zones.iter().any(|z| *z == member.zone) {
            continue;
        }
        zones.push(&member.zone);
        chosen.push(member.node_id.clone());
        if chosen.len() as u32 >= copies {
            break;
        }
    }
    chosen
}

/// Every member (not `draining`, not `removed`) by score for `set_id`, highest
/// first, `node_id` ascending on a tie. `homes` walks this; a replacement
/// walks it past the homes (step 12).
pub fn ranking<'a>(set_id: &str, members: &'a [Member]) -> Vec<&'a Member> {
    let mut ranked: Vec<(f64, &Member)> = members
        .iter()
        .filter(|m| m.state.member())
        .map(|m| (score(set_id, &m.node_id, m.weight), m))
        .collect();
    ranked.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.node_id.cmp(&b.1.node_id))
    });
    ranked.into_iter().map(|(_, member)| member).collect()
}

/// Green: `copies` in-sync copies on `up` nodes. Yellow: still able to ack.
/// Red: fewer in-sync copies than `ack`.
pub fn set_health(copies: u32, ack: u32, in_sync_on_up: u32) -> Health {
    if copies > 0 && in_sync_on_up >= copies {
        Health::Green
    } else if in_sync_on_up >= ack {
        Health::Yellow
    } else {
        Health::Red
    }
}

fn score(set_id: &str, node_id: &str, weight: i32) -> f64 {
    let key = format!("{set_id}:{node_id}");
    let hash = xxh3_64(key.as_bytes());
    // (hash + 1) / 2^64, in (0, 1].
    let u = (hash as f64 + 1.0) / 18_446_744_073_709_551_616.0;
    let u = u.clamp(f64::MIN_POSITIVE, 1.0 - f64::EPSILON);
    let weight = if weight <= 0 { 1.0 } else { weight as f64 };
    -weight / u.ln()
}

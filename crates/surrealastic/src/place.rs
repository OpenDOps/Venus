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
        let (parsed, known) = Self::parse_checked(state);
        if !known {
            eprintln!("surrealastic: unrecognized repl_node.state {state:?}; treating as down");
        }
        parsed
    }

    fn parse_checked(state: &str) -> (Self, bool) {
        match state {
            "up" => (NodeState::Up, true),
            "suspect" => (NodeState::Suspect, true),
            "down" => (NodeState::Down, true),
            "draining" => (NodeState::Draining, true),
            "removed" => (NodeState::Removed, true),
            _ => (NodeState::Down, false),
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

/// A set that parked a body every copy refused (scale-audit M7, D6) reads
/// yellow: its copies are in sync, but word search lacks the item until an
/// operator acts. Red stays red: a parked body does not hide a set that
/// cannot ack.
pub fn parked_health(health: Health, parked: bool) -> Health {
    match (health, parked) {
        (Health::Green, true) => Health::Yellow,
        (health, _) => health,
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

#[cfg(test)]
mod tests {
    use super::{parked_health, set_health, Health, NodeState};

    #[test]
    fn a_parked_set_is_yellow_unless_it_is_red() {
        assert_eq!(parked_health(Health::Green, true), Health::Yellow);
        assert_eq!(parked_health(Health::Green, false), Health::Green);
        assert_eq!(parked_health(Health::Yellow, true), Health::Yellow);
        assert_eq!(parked_health(Health::Red, true), Health::Red);
        assert_eq!(set_health(2, 1, 2), Health::Green);
    }

    #[test]
    fn node_state_parse_distinguishes_down_from_unknown() {
        assert_eq!(NodeState::parse_checked("up"), (NodeState::Up, true));
        assert_eq!(
            NodeState::parse_checked("suspect"),
            (NodeState::Suspect, true)
        );
        assert_eq!(NodeState::parse_checked("down"), (NodeState::Down, true));
        assert_eq!(
            NodeState::parse_checked("draining"),
            (NodeState::Draining, true)
        );
        assert_eq!(
            NodeState::parse_checked("removed"),
            (NodeState::Removed, true)
        );
        assert_eq!(
            NodeState::parse_checked("future_state"),
            (NodeState::Down, false)
        );
        assert_eq!(NodeState::parse("down"), NodeState::Down);
        assert_eq!(NodeState::parse("future_state"), NodeState::Down);
    }
}

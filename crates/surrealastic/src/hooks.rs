//! Owner hooks. Step 8 calls them. The layer does not know what they do.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::future::Future;
use std::pin::Pin;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Implemented by the process that owns the data inside a replica set.
pub trait Owner: Send + Sync {
    /// Statements applied to a new copy before its first entry. Empty is fine.
    fn schema<'a>(&'a self, _set: &'a str) -> BoxFut<'a, anyhow::Result<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn rebuild<'a>(&'a self, set: &'a str) -> BoxFut<'a, anyhow::Result<()>>;
    /// Entries a takeover discarded, by tag, and the items their commits
    /// named. A tag names work to re-derive from the current source (for
    /// Venus, the doc at git HEAD), not a saved input to replay: a later job
    /// for the same doc may already have committed, and replaying the old
    /// input would move the doc backwards. A re-run must be idempotent
    /// (review L4). The items are the `item` strings of the discarded
    /// commits' `_layout_commit` rows, in lsn order, a repeat kept when two
    /// commits named one item (scale-audit M22, D16): an owner that
    /// re-derives by item merges them, deduplicated; one that re-runs by tag
    /// alone ignores them. Empty for a tail without layout commits.
    fn lost<'a>(
        &'a self,
        set: &'a str,
        tags: &'a [String],
        items: &'a [String],
    ) -> BoxFut<'a, anyhow::Result<()>>;
}

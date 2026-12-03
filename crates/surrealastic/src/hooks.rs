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
    /// Entries a takeover discarded, by tag. A tag names work to re-derive
    /// from the current source (for Venus, the doc at git HEAD), not a saved
    /// input to replay: a later job for the same doc may already have
    /// committed, and replaying the old input would move the doc backwards.
    /// A re-run must be idempotent (review L4).
    fn lost<'a>(&'a self, set: &'a str, tags: &'a [String]) -> BoxFut<'a, anyhow::Result<()>>;
}

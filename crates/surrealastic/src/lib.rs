//! Surrealastic. Replication and layout for any SurrealDB database.
//! No page, doc, or field hash.
//! SPDX-License-Identifier: MIT OR Apache-2.0

mod body;
mod cluster;
mod config;
mod guard;
mod hooks;
mod http;
pub mod journal;
mod layout;
mod link;
mod monitor;
mod place;
mod router;
mod store;
mod writer;

pub use body::{accept_sql, Body};
pub use cluster::{migrate, Cluster, Fault, SnapshotStage};
pub use config::{Config, Speculative};
pub use guard::{ApplyReply, ApplyStatus, Entry};
pub use hooks::{BoxFut, Owner};
pub use layout::{
    built_databases, log_tail_start, pack_items, remove_database, shard_for, shard_set_id,
    shards_for, Item, Layout, PartialShard, ReadOut, ShardLag,
};
pub use link::{dial_wss, DIAL_TIMEOUT};
pub use monitor::{Monitor, MONITOR_LEASE};
pub use place::{homes, set_health, Health, Member, NodeState};
pub use router::Router;
pub use store::{CopyRow, LayoutRow, SetRow};
pub use writer::{built_database, Writer, BASE_TAG, HOLE_TAG};

/// The map's statements, for a test that drives them without a cluster: two
/// removals of one set's copies at once (scale-audit M21), and the position
/// sweep against the first row a removal holds (M21F). Test builds only.
#[cfg(feature = "fault")]
pub use store::{claim_lease, ensure_lease, remove_copy_row, set_copy_positions};

/// Guarded write against one copy. The writer fans this out. Tests use it for
/// the replies a single copy gives: `already`, `gap`, `divergent`.
#[cfg(feature = "fault")]
pub async fn apply(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    database: &str,
    entry: &Entry,
) -> anyhow::Result<ApplyReply> {
    let conn = cluster.conn(node_id, url).await?;
    link::apply(&conn, namespace, database, entry, entry.fence)
        .await
        .map_err(Into::into)
}

/// `_repl:state` on one copy. Tests use it to prove a failed read is not
/// applied 0 (recover-5 H1).
pub async fn repl_state_row(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    database: &str,
) -> anyhow::Result<Option<(i64, i64, i64)>> {
    let conn = cluster.conn(node_id, url).await?;
    link::repl_state_row(&conn, namespace, database).await
}

pub async fn log_ids(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<i64>> {
    let conn = cluster.conn(node_id, url).await?;
    link::log_ids(&conn, namespace, database, from, to).await
}

pub async fn explain_log(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<String> {
    let conn = cluster.conn(node_id, url).await?;
    link::explain_log(&conn, namespace, database, from, to).await
}

/// Any statement on one copy, as root. Tests use it to read and change a
/// copy directly; nothing in a release build does (review L9).
#[cfg(feature = "fault")]
pub async fn raw(
    cluster: &Cluster,
    node_id: &str,
    url: &str,
    namespace: &str,
    database: &str,
    sql: &str,
) -> anyhow::Result<String> {
    let conn = cluster.maint_conn(node_id, url).await?;
    link::raw(&conn, namespace, database, sql).await
}

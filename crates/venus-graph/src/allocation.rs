//! Wiki layout in Postgres. Step 3 `search_*` rows are copied into `layout_db`
//! and those tables are dropped. A second call does not change the map.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Context;
use sqlx::PgPool;
use surrealastic::{homes, shard_set_id, Member, NodeState};

use crate::{DEV_REPLICA_COUNT, DEV_SHARD_COUNT, WORKSPACE_ID};

/// Graph node, then the two search nodes. Zones differ so placement can use both.
const NODES: &[(&str, &str, &str, &str)] = &[
    ("0", "graph", "http://127.0.0.1:28730", "0"),
    ("1", "search", "http://127.0.0.1:28731", "1"),
    ("2", "search", "http://127.0.0.1:28732", "2"),
];

/// The two extra graph copies of step 13 (`GRAPH_COPIES` 3). Seeded only when
/// a wiki needs three graph copies, so a dev setup keeps its one graph node.
const GRAPH_NODES: &[(&str, &str, &str, &str)] = &[
    ("4", "graph", "http://127.0.0.1:28734", "4"),
    ("5", "graph", "http://127.0.0.1:28735", "5"),
];

pub const LAYOUT_EPOCH: i32 = 1;

/// `GRAPH_COPIES` from the environment (1 in dev, 3 in HA).
fn graph_copies_from_env() -> i32 {
    i32::try_from(surrealastic::Config::from_env().graph_copies.max(1)).unwrap_or(1)
}

/// A majority of `copies`: 1 of 1, 2 of 3.
pub fn graph_ack(copies: i32) -> i32 {
    copies / 2 + 1
}

/// Give a wiki's graph `copies` copies, acked on a majority (step 13). Seeds
/// graph nodes 4 and 5 when more than one copy is wanted. An existing commit
/// set is raised in place: `copies` first, while `ack` stays where it was
/// until the writer's placement sees a majority of the copies `in_sync` and
/// promotes it (scale-audit D14), so no write waits for the join. Placement
/// adds the new copies as `joining`, filled by snapshot from an in-sync copy
/// plus catch-up. Never lowers the count.
pub async fn set_graph_copies(database_url: &str, ws: &str, copies: i32) -> anyhow::Result<()> {
    validate_workspace_id(ws)?;
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    graph_copies_pool(&pool, ws, copies).await
}

fn validate_graph_copies(ws: &str, copies: i32) -> anyhow::Result<()> {
    if copies < 1 {
        anyhow::bail!("invalid graph copies {copies} for workspace {ws} (must be >= 1)");
    }
    Ok(())
}

/// `copies` only: `ack` follows once the new copies are `in_sync` (the
/// writer's placement promotes it to [`graph_ack`], scale-audit D14).
async fn graph_copies_pool(pool: &PgPool, ws: &str, copies: i32) -> anyhow::Result<()> {
    validate_workspace_id(ws)?;
    validate_graph_copies(ws, copies)?;
    if copies > 1 {
        seed(pool, GRAPH_NODES).await?;
    }
    sqlx::query("UPDATE repl_set SET copies = $2 WHERE set_id = $1 AND copies < $2")
        .bind(commit_set_id(ws))
        .bind(copies)
        .execute(pool)
        .await
        .context("raise graph copies")?;
    Ok(())
}

pub fn db_id(ws: &str) -> String {
    format!("search:{ws}")
}

/// A workspace id is a hyphenated UUID, the product's form (`-` at 8, 13, 18,
/// 23 and a hex digit elsewhere), or the documented test form `[a-z0-9]+`
/// (`h16<pid>`, `gcp<pid>`, ...). It becomes a database name
/// (`{ws}_{epoch}_{shard}`), a set id (`search:{ws}`) and a lease name, so it
/// is checked before any of them is built: `⟩`, `;`, `%`, `_`, CR, LF and
/// spaces are refused (review M2).
pub fn validate_workspace_id(ws: &str) -> anyhow::Result<()> {
    let bytes = ws.as_bytes();
    let uuid = bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        });
    let bare = !bytes.is_empty()
        && bytes
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    if !(uuid || bare) {
        anyhow::bail!("invalid workspace id {ws:?}: must be a hyphenated UUID or [a-z0-9]+");
    }
    Ok(())
}

pub fn commit_set_id(ws: &str) -> String {
    format!("graph:{ws}")
}

pub fn lease_name(ws: &str) -> String {
    format!("writer:{ws}")
}

pub fn graph_database(ws: &str) -> String {
    ws.to_string()
}

pub fn shard_database(ws: &str, epoch: i32, shard: i32) -> String {
    format!("{ws}_{epoch}_{shard}")
}

/// One wiki's layout row and how many sets it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiLayout {
    pub db_id: String,
    pub commit_set: String,
    pub epoch: i32,
    pub shard_count: i32,
    pub replica_count: i32,
    pub shard_ack: i32,
    pub search_sets: i64,
    pub commit_copies: i64,
}

/// Run the surrealastic migration, carry `search_cluster` into `layout_db`, drop
/// the step 3 tables, and seed the fixture wiki when nothing was carried.
pub async fn migrate_allocation(database_url: &str) -> anyhow::Result<()> {
    surrealastic::migrate(database_url)
        .await
        .context("repl map")?;
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    let carried = read_legacy(&pool).await?;
    drop_legacy(&pool).await?;
    seed_nodes(&pool).await?;
    if carried.is_empty() {
        ensure_wiki_pool(
            &pool,
            WORKSPACE_ID,
            i32::try_from(DEV_SHARD_COUNT).expect("shard_count"),
            i32::try_from(DEV_REPLICA_COUNT).expect("replica_count"),
        )
        .await?;
    } else {
        for (ws, shard_count, replica_count) in carried {
            ensure_wiki_pool(&pool, &ws, shard_count, replica_count).await?;
        }
    }
    crate::jobs::ensure_graph_jobs(&pool).await?;
    Ok(())
}

/// Insert a wiki that is not already in `layout_db`. Existing rows stay as
/// they are. A workspace id that is not a UUID (or the test form) is refused
/// before anything connects.
pub async fn ensure_wiki(
    database_url: &str,
    ws: &str,
    shard_count: i32,
    replica_count: i32,
) -> anyhow::Result<()> {
    validate_workspace_id(ws)?;
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    seed_nodes(&pool).await?;
    ensure_wiki_pool(&pool, ws, shard_count, replica_count).await
}

/// Point a node at a different SurrealDB URL. Used when the graph port is not :28730.
pub async fn set_node_url(database_url: &str, node_id: &str, url: &str) -> anyhow::Result<()> {
    if node_id.is_empty() || !node_id.bytes().all(|b| b.is_ascii_digit()) {
        anyhow::bail!("invalid node id {node_id:?}: must be [0-9]+");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        anyhow::bail!("invalid node url {url:?}: whitespace and control characters are refused");
    }
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    sqlx::query("UPDATE repl_node SET url = $2 WHERE node_id = $1")
        .bind(node_id)
        .bind(url)
        .execute(&pool)
        .await
        .context("set node url")?;
    Ok(())
}

pub async fn wiki_layout(database_url: &str, ws: &str) -> anyhow::Result<WikiLayout> {
    validate_workspace_id(ws)?;
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    let id = db_id(ws);
    let row = sqlx::query_as::<_, (String, String, i32, i32, i32, i32)>(
        "SELECT db_id, commit_set, epoch, shard_count, replica_count, shard_ack
         FROM layout_db WHERE db_id = $1",
    )
    .bind(&id)
    .fetch_optional(&pool)
    .await
    .context("load layout_db")?
    .context("layout_db row missing")?;
    // A prefix match, not `LIKE`: `_` and `%` in an id would be wildcards (review M2).
    let search_sets = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM repl_set WHERE starts_with(set_id, $1) AND pool = 'search'",
    )
    .bind(format!("{id}:"))
    .fetch_one(&pool)
    .await
    .context("count search sets")?;
    let commit_copies =
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM repl_copy WHERE set_id = $1")
            .bind(&row.1)
            .fetch_one(&pool)
            .await
            .context("count commit copies")?;
    Ok(WikiLayout {
        db_id: row.0,
        commit_set: row.1,
        epoch: row.2,
        shard_count: row.3,
        replica_count: row.4,
        shard_ack: row.5,
        search_sets,
        commit_copies,
    })
}

/// `(set_id, node_id)` pairs for one wiki, ordered.
pub async fn copy_pairs(database_url: &str, ws: &str) -> anyhow::Result<Vec<(String, String)>> {
    validate_workspace_id(ws)?;
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    // A prefix match, not `LIKE`: `_` and `%` in an id would be wildcards (review M2).
    let prefix = format!("{}:", db_id(ws));
    let commit = commit_set_id(ws);
    let rows = sqlx::query_as::<_, (String, String)>(
        "SELECT set_id, node_id FROM repl_copy
         WHERE set_id = $1 OR starts_with(set_id, $2)
         ORDER BY set_id, node_id",
    )
    .bind(commit)
    .bind(prefix)
    .fetch_all(&pool)
    .await
    .context("list copies")?;
    Ok(rows)
}

pub async fn legacy_table_names(database_url: &str) -> anyhow::Result<Vec<String>> {
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT table_name FROM information_schema.tables
         WHERE table_schema = 'public'
           AND table_name IN ('search_node', 'search_allocation', 'search_cluster')
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .context("legacy tables")?;
    Ok(rows)
}

/// Stable text of the map. A second migrate must produce the same text.
pub async fn map_snapshot(database_url: &str) -> anyhow::Result<Vec<String>> {
    let pool = PgPool::connect(database_url)
        .await
        .context("connect allocation postgres")?;
    let mut lines = Vec::new();
    let layouts = sqlx::query_as::<_, (String, String, i32, i32, i32, i32)>(
        "SELECT db_id, commit_set, epoch, shard_count, replica_count, shard_ack
         FROM layout_db ORDER BY db_id",
    )
    .fetch_all(&pool)
    .await
    .context("snapshot layout")?;
    for row in layouts {
        lines.push(format!(
            "layout {} {} epoch {} shards {} replica {} ack {}",
            row.0, row.1, row.2, row.3, row.4, row.5
        ));
    }
    let sets = sqlx::query_as::<_, (String, String, String, String, i32, i32, String)>(
        "SELECT set_id, pool, namespace, database, copies, ack, lease
         FROM repl_set ORDER BY set_id",
    )
    .fetch_all(&pool)
    .await
    .context("snapshot sets")?;
    for row in sets {
        lines.push(format!(
            "set {} {} {} {} copies {} ack {} lease {}",
            row.0, row.1, row.2, row.3, row.4, row.5, row.6
        ));
    }
    let copies = sqlx::query_as::<_, (String, String, String, i64)>(
        "SELECT set_id, node_id, state, applied_lsn FROM repl_copy ORDER BY set_id, node_id",
    )
    .fetch_all(&pool)
    .await
    .context("snapshot copies")?;
    for row in copies {
        lines.push(format!("copy {} {} {} {}", row.0, row.1, row.2, row.3));
    }
    let nodes = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT node_id, pool, url, zone FROM repl_node ORDER BY node_id",
    )
    .fetch_all(&pool)
    .await
    .context("snapshot nodes")?;
    for row in nodes {
        lines.push(format!("node {} {} {} {}", row.0, row.1, row.2, row.3));
    }
    Ok(lines)
}

async fn read_legacy(pool: &PgPool) -> anyhow::Result<Vec<(String, i32, i32)>> {
    let exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT 1 FROM information_schema.tables
            WHERE table_schema = 'public' AND table_name = 'search_cluster'
         )",
    )
    .fetch_one(pool)
    .await
    .context("search_cluster exists")?;
    if !exists {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, (String, i32, i32)>(
        "SELECT workspace_id::text, shard_count, replica_count FROM search_cluster",
    )
    .fetch_all(pool)
    .await
    .context("read search_cluster")?;
    Ok(rows)
}

async fn drop_legacy(pool: &PgPool) -> anyhow::Result<()> {
    for table in ["search_allocation", "search_node", "search_cluster"] {
        sqlx::raw_sql(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(pool)
            .await
            .with_context(|| format!("drop {table}"))?;
    }
    Ok(())
}

async fn seed_nodes(pool: &PgPool) -> anyhow::Result<()> {
    seed(pool, NODES).await?;
    if graph_copies_from_env() > 1 {
        seed(pool, GRAPH_NODES).await?;
    }
    Ok(())
}

fn validate_seed_url(url: &str) -> anyhow::Result<&'static str> {
    if url.starts_with("https://") || url.starts_with("wss://") {
        Ok("https/tls")
    } else if url.starts_with("http://") || url.starts_with("ws://") {
        Ok("http/plain")
    } else {
        anyhow::bail!(
            "invalid node url {url:?}: scheme must be one of http://, https://, ws://, wss://"
        )
    }
}

async fn seed(pool: &PgPool, nodes: &[(&str, &str, &str, &str)]) -> anyhow::Result<()> {
    for (node_id, pool_name, url, zone) in nodes {
        let probe = validate_seed_url(url)?;
        let inserted = sqlx::query(
            "INSERT INTO repl_node (node_id, pool, url, zone, weight, state)
             VALUES ($1, $2, $3, $4, 1, 'up')
             ON CONFLICT (node_id) DO NOTHING",
        )
        .bind(*node_id)
        .bind(*pool_name)
        .bind(*url)
        .bind(*zone)
        .execute(pool)
        .await
        .context("seed repl_node")?
        .rows_affected();
        if inserted > 0 {
            eprintln!("venus-graph: seeded node {node_id} ({url}) with {probe} probe");
        }
    }
    Ok(())
}

async fn ensure_wiki_pool(
    pool: &PgPool,
    ws: &str,
    shard_count: i32,
    replica_count: i32,
) -> anyhow::Result<()> {
    validate_workspace_id(ws)?;
    if shard_count < 1 {
        anyhow::bail!("shard_count {shard_count}");
    }
    let id = db_id(ws);
    let commit = commit_set_id(ws);
    let lease = lease_name(ws);
    sqlx::query(
        "INSERT INTO repl_lease (name, holder, fence, lease_until)
         VALUES ($1, '', 0, '-infinity')
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(&lease)
    .execute(pool)
    .await
    .context("seed lease")?;
    sqlx::query(
        "INSERT INTO layout_db
            (db_id, commit_set, epoch, shard_count, shard_count_next, replica_count, shard_ack)
         VALUES ($1, $2, $3, $4, NULL, $5, 1)
         ON CONFLICT (db_id) DO NOTHING",
    )
    .bind(&id)
    .bind(&commit)
    .bind(LAYOUT_EPOCH)
    .bind(shard_count)
    .bind(replica_count)
    .execute(pool)
    .await
    .context("seed layout_db")?;
    insert_set(
        pool,
        &commit,
        "graph",
        "graph",
        &graph_database(ws),
        1,
        1,
        &lease,
    )
    .await?;
    for node in homes(&commit, 1, &members("graph")) {
        insert_copy(pool, &commit, &node).await?;
    }
    // The first graph copy holds the history; more copies join it (step 13).
    let graph_copies = graph_copies_from_env();
    if graph_copies > 1 {
        graph_copies_pool(pool, ws, graph_copies).await?;
    }
    let copies = u32::try_from(replica_count + 1).unwrap_or(1);
    for shard in 0..shard_count {
        let set = shard_set_id(&id, LAYOUT_EPOCH, shard);
        insert_set(
            pool,
            &set,
            "search",
            "search",
            &shard_database(ws, LAYOUT_EPOCH, shard),
            i32::try_from(copies).unwrap_or(1),
            1,
            &lease,
        )
        .await?;
        for node in homes(&set, copies, &members("search")) {
            insert_copy(pool, &set, &node).await?;
        }
    }
    Ok(())
}

fn members(pool_name: &str) -> Vec<Member> {
    NODES
        .iter()
        .filter(|(_, pool, _, _)| *pool == pool_name)
        .map(|(node_id, _, _, zone)| Member {
            node_id: (*node_id).to_string(),
            zone: (*zone).to_string(),
            weight: 1,
            state: NodeState::Up,
        })
        .collect()
}

async fn insert_set(
    pool: &PgPool,
    set_id: &str,
    pool_name: &str,
    namespace: &str,
    database: &str,
    copies: i32,
    ack: i32,
    lease: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO repl_set (set_id, pool, namespace, database, copies, ack, lease)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (set_id) DO NOTHING",
    )
    .bind(set_id)
    .bind(pool_name)
    .bind(namespace)
    .bind(database)
    .bind(copies)
    .bind(ack)
    .bind(lease)
    .execute(pool)
    .await
    .context("seed repl_set")?;
    Ok(())
}

async fn insert_copy(pool: &PgPool, set_id: &str, node_id: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO repl_copy (set_id, node_id, state, applied_lsn)
         VALUES ($1, $2, 'in_sync', 0)
         ON CONFLICT (set_id, node_id) DO NOTHING",
    )
    .bind(set_id)
    .bind(node_id)
    .execute(pool)
    .await
    .context("seed repl_copy")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{graph_ack, validate_graph_copies, validate_workspace_id};

    #[test]
    fn graph_copies_rejects_zero_and_negative() {
        assert!(validate_graph_copies("ws1", 1).is_ok());
        assert!(validate_graph_copies("ws1", 3).is_ok());
        let err = validate_graph_copies("ws1", 0).unwrap_err().to_string();
        assert!(err.contains("ws1") && err.contains("0"), "{err}");
        assert!(validate_graph_copies("ws1", -1).is_err());
        assert_eq!(graph_ack(1), 1);
        assert_eq!(graph_ack(3), 2);
    }

    /// Review M2: a workspace id is a hyphenated UUID or the documented test
    /// form `[a-z0-9]+`. Every id the workspace's tests use is listed here.
    #[test]
    fn workspace_id_accepts_uuid_and_the_test_form() {
        let pid = std::process::id();
        for ok in [
            crate::WORKSPACE_ID,
            "22222222-2222-4222-8222-222222222222",
            "00000000-0000-4000-8000-000000001234",
            &format!("{pid:08x}-1111-4111-a111-{:012x}", pid),
            &format!("{pid:08}-0000-4000-8000-{pid:012}"),
            &format!("h16{pid}"),
            &format!("gcp{pid}"),
            &format!("gcph19{pid}"),
            &format!("schgraph{pid}"),
            "a",
            "0",
        ] {
            assert!(validate_workspace_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "a⟩; REMOVE DATABASE ⟨b",
            "a⟨b",
            "ws_with_underscore",
            "ws%wild",
            "ws\r\ninjected",
            "ws x",
            "not-a-uuid",
            "22222222-2222-4222-8222-22222222222",   // 35
            "222222222-2222-4222-8222-222222222222", // dash at 9
            "2222222z-2222-4222-8222-222222222222",
            "ws;x",
            "ws'x",
            "wé",
        ] {
            let err = validate_workspace_id(bad).expect_err(bad);
            assert!(err.to_string().contains("invalid workspace id"), "{err}");
        }
    }

    /// Review M2: the entry points refuse a bad workspace id before anything
    /// is named or Postgres is reached (the address here accepts nothing).
    #[tokio::test]
    async fn entry_points_refuse_invalid_workspace_id_before_connecting() {
        let bogus_pg = "postgres://127.0.0.1:1/unused";
        for bad in [
            "",
            "a⟩; REMOVE DATABASE ⟨b",
            "ws_with_underscore",
            "ws%wild",
            "ws\r\ninjected",
            "not-a-uuid",
        ] {
            let err = super::ensure_wiki(bogus_pg, bad, 1, 1)
                .await
                .expect_err("ensure_wiki must refuse bad workspace id");
            assert!(
                format!("{err:#}").contains("invalid workspace id"),
                "ensure_wiki({bad:?}) should fail validation before connecting: {err:#}"
            );
            let err = super::wiki_layout(bogus_pg, bad)
                .await
                .expect_err("wiki_layout must refuse bad workspace id");
            assert!(
                format!("{err:#}").contains("invalid workspace id"),
                "wiki_layout({bad:?}) should fail validation before connecting: {err:#}"
            );
            let err = super::copy_pairs(bogus_pg, bad)
                .await
                .expect_err("copy_pairs must refuse bad workspace id");
            assert!(
                format!("{err:#}").contains("invalid workspace id"),
                "copy_pairs({bad:?}) should fail validation before connecting: {err:#}"
            );
            let err = super::set_graph_copies(bogus_pg, bad, 3)
                .await
                .expect_err("set_graph_copies must refuse bad workspace id");
            assert!(
                format!("{err:#}").contains("invalid workspace id"),
                "set_graph_copies({bad:?}) should fail validation before connecting: {err:#}"
            );
        }
    }
}

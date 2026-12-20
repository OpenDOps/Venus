//! Postgres map: leases, nodes, sets, copies. The log does not live here.
//! SPDX-License-Identifier: MIT OR Apache-2.0

#[cfg(feature = "fault")]
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context;
use sqlx::PgPool;

#[cfg(feature = "fault")]
static COPY_STATE_WRITES: AtomicU64 = AtomicU64::new(0);

/// Test hook: `set_copy_state` calls still to fail (review L9).
#[cfg(feature = "fault")]
static COPY_STATE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Test hook: the next `count` writes of a copy's state fail as a Postgres
/// error would, before the transaction opens.
#[cfg(feature = "fault")]
pub fn fail_copy_states(count: u64) {
    COPY_STATE_FAILURES.store(count, Ordering::Relaxed);
}

/// Test hook point: `true` when this `set_copy_state` should fail.
#[cfg(feature = "fault")]
fn take_copy_state_failure() -> bool {
    COPY_STATE_FAILURES
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
            left.checked_sub(1)
        })
        .is_ok()
}

use crate::place::Health;

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS repl_lease (
    name TEXT PRIMARY KEY,
    holder TEXT NOT NULL,
    fence BIGINT NOT NULL,
    lease_until TIMESTAMPTZ NOT NULL
);

CREATE TABLE IF NOT EXISTS repl_node (
    node_id TEXT PRIMARY KEY,
    pool TEXT NOT NULL CHECK (pool IN ('graph', 'search')),
    url TEXT NOT NULL,
    zone TEXT NOT NULL,
    weight INT NOT NULL DEFAULT 1,
    state TEXT NOT NULL CHECK (state IN ('up', 'suspect', 'down', 'draining')),
    state_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS repl_set (
    set_id TEXT PRIMARY KEY,
    pool TEXT NOT NULL CHECK (pool IN ('graph', 'search')),
    namespace TEXT NOT NULL,
    database TEXT NOT NULL,
    copies INT NOT NULL,
    ack INT NOT NULL,
    lease TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS repl_copy (
    set_id TEXT NOT NULL REFERENCES repl_set (set_id),
    node_id TEXT NOT NULL REFERENCES repl_node (node_id),
    state TEXT NOT NULL CHECK (state IN ('joining', 'in_sync', 'lagging', 'refused', 'failed')),
    applied_lsn BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (set_id, node_id)
);

-- Step 12: node ids come from this sequence and are never reused. A removed
-- node keeps its row with state `removed`.
CREATE SEQUENCE IF NOT EXISTS repl_node_seq;
ALTER TABLE repl_node DROP CONSTRAINT IF EXISTS repl_node_state_check;
ALTER TABLE repl_node ADD CONSTRAINT repl_node_state_check
    CHECK (state IN ('up', 'suspect', 'down', 'draining', 'removed'));

ALTER TABLE repl_copy DROP CONSTRAINT IF EXISTS repl_copy_state_check;
ALTER TABLE repl_copy ADD CONSTRAINT repl_copy_state_check
    CHECK (state IN ('joining', 'in_sync', 'lagging', 'refused', 'failed'));

-- NULL means this copy still serves repl_set.database. A rebuild writes a
-- second database and stores its name here only while this process holds the
-- lease fence. Readers follow the column. The previous database stays until
-- that update commits.
ALTER TABLE repl_copy ADD COLUMN IF NOT EXISTS database TEXT;

-- Why a copy is `failed` (review D7). The next writer repairs `divergent`
-- (refill or snapshot). `version` and `refused_again` are rebuilt once the
-- copy's version matches an in-sync copy's again (scale-audit M8 for
-- `refused_again`, which placement also replaces after REPL_REALLOCATE_DELAY_MS).
-- `survivor` (review D8) is a copy that still holds the
-- history of before a commit set restarted from lsn 0: it is left alone until
-- an operator exports it. `parked` (scale-audit M7, D6) is on every copy of a
-- shard set that parked a body every copy refused: the copies stay `in_sync`
-- and the set reads yellow until the item lands (a later version, or a
-- refill). NULL for any other state, and for a `failed` row written before
-- this column existed. No semicolons here: the DDL is split on them.
ALTER TABLE repl_copy ADD COLUMN IF NOT EXISTS reason TEXT;
ALTER TABLE repl_copy DROP CONSTRAINT IF EXISTS repl_copy_reason_check;
ALTER TABLE repl_copy ADD CONSTRAINT repl_copy_reason_check
    CHECK (reason IS NULL OR reason IN ('divergent', 'version', 'refused_again', 'survivor', 'parked'));

-- Build slots per node, shared by every process (review M8, D11). A snapshot
-- or a refill into a node holds one row while it imports. At most
-- REPL_MAX_BUILDS_PER_NODE slots exist per node. A row past `expires` is free:
-- a crashed holder's slot comes back after one lease.
CREATE TABLE IF NOT EXISTS repl_build (
    node_id TEXT NOT NULL,
    slot INT NOT NULL,
    holder TEXT NOT NULL,
    token BIGINT NOT NULL,
    expires TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (node_id, slot)
);

CREATE TABLE IF NOT EXISTS layout_db (
    db_id TEXT PRIMARY KEY,
    commit_set TEXT NOT NULL,
    epoch INT NOT NULL,
    shard_count INT NOT NULL,
    shard_count_next INT,
    replica_count INT NOT NULL,
    shard_ack INT NOT NULL
);

-- A claim asks whether a set is a commit set by this column.
CREATE INDEX IF NOT EXISTS layout_db_commit_set ON layout_db (commit_set);

ALTER TABLE repl_node DROP CONSTRAINT IF EXISTS repl_node_weight_check;
ALTER TABLE repl_node ADD CONSTRAINT repl_node_weight_check
    CHECK (weight >= 0);

ALTER TABLE repl_set DROP CONSTRAINT IF EXISTS repl_set_copies_ack_check;
ALTER TABLE repl_set ADD CONSTRAINT repl_set_copies_ack_check
    CHECK (copies >= 1 AND ack >= 1 AND ack <= copies);

ALTER TABLE layout_db DROP CONSTRAINT IF EXISTS layout_db_shard_count_check;
ALTER TABLE layout_db ADD CONSTRAINT layout_db_shard_count_check
    CHECK (shard_count >= 1 AND (shard_count_next IS NULL OR shard_count_next >= 1));

"#;

const FUNCTION: &str = r#"
CREATE OR REPLACE FUNCTION repl_map_notify() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('repl_map', TG_TABLE_NAME);
    RETURN NULL;
END;
$$;
"#;

const TRIGGERS: &str = r#"
DROP TRIGGER IF EXISTS repl_node_notify ON repl_node;
DROP TRIGGER IF EXISTS repl_node_notify_upd ON repl_node;
CREATE TRIGGER repl_node_notify
    AFTER INSERT OR DELETE ON repl_node
    FOR EACH ROW EXECUTE FUNCTION repl_map_notify();
CREATE TRIGGER repl_node_notify_upd
    AFTER UPDATE ON repl_node
    FOR EACH ROW
    WHEN (
        OLD.pool IS DISTINCT FROM NEW.pool
        OR OLD.url IS DISTINCT FROM NEW.url
        OR OLD.zone IS DISTINCT FROM NEW.zone
        OR OLD.weight IS DISTINCT FROM NEW.weight
        OR OLD.state IS DISTINCT FROM NEW.state
    )
    EXECUTE FUNCTION repl_map_notify();

DROP TRIGGER IF EXISTS repl_set_notify ON repl_set;
DROP TRIGGER IF EXISTS repl_set_notify_upd ON repl_set;
CREATE TRIGGER repl_set_notify
    AFTER INSERT OR DELETE ON repl_set
    FOR EACH ROW EXECUTE FUNCTION repl_map_notify();
CREATE TRIGGER repl_set_notify_upd
    AFTER UPDATE ON repl_set
    FOR EACH ROW
    WHEN (
        OLD.pool IS DISTINCT FROM NEW.pool
        OR OLD.namespace IS DISTINCT FROM NEW.namespace
        OR OLD.database IS DISTINCT FROM NEW.database
        OR OLD.copies IS DISTINCT FROM NEW.copies
        OR OLD.ack IS DISTINCT FROM NEW.ack
        OR OLD.lease IS DISTINCT FROM NEW.lease
    )
    EXECUTE FUNCTION repl_map_notify();

DROP TRIGGER IF EXISTS repl_copy_notify ON repl_copy;
DROP TRIGGER IF EXISTS repl_copy_notify_upd ON repl_copy;
CREATE TRIGGER repl_copy_notify
    AFTER INSERT OR DELETE ON repl_copy
    FOR EACH ROW EXECUTE FUNCTION repl_map_notify();
CREATE TRIGGER repl_copy_notify_upd
    AFTER UPDATE ON repl_copy
    FOR EACH ROW
    WHEN (
        OLD.state IS DISTINCT FROM NEW.state
        OR OLD.database IS DISTINCT FROM NEW.database
        OR OLD.reason IS DISTINCT FROM NEW.reason
    )
    EXECUTE FUNCTION repl_map_notify();

DROP TRIGGER IF EXISTS layout_db_notify ON layout_db;
DROP TRIGGER IF EXISTS layout_db_notify_upd ON layout_db;
CREATE TRIGGER layout_db_notify
    AFTER INSERT OR DELETE ON layout_db
    FOR EACH ROW EXECUTE FUNCTION repl_map_notify();
CREATE TRIGGER layout_db_notify_upd
    AFTER UPDATE ON layout_db
    FOR EACH ROW
    WHEN (
        OLD.commit_set IS DISTINCT FROM NEW.commit_set
        OR OLD.epoch IS DISTINCT FROM NEW.epoch
        OR OLD.shard_count IS DISTINCT FROM NEW.shard_count
        OR OLD.shard_count_next IS DISTINCT FROM NEW.shard_count_next
        OR OLD.replica_count IS DISTINCT FROM NEW.replica_count
        OR OLD.shard_ack IS DISTINCT FROM NEW.shard_ack
    )
    EXECUTE FUNCTION repl_map_notify();
"#;

/// Create the layer tables. Idempotent. Does not touch Venus `search_*` tables.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    for statement in split_sql(DDL) {
        sqlx::raw_sql(&statement)
            .execute(pool)
            .await
            .with_context(|| format!("repl ddl: {statement}"))?;
    }
    sqlx::raw_sql(FUNCTION)
        .execute(pool)
        .await
        .context("repl notify function")?;
    for statement in split_sql(TRIGGERS) {
        sqlx::raw_sql(&statement)
            .execute(pool)
            .await
            .with_context(|| format!("repl trigger: {statement}"))?;
    }
    Ok(())
}

fn split_sql(sql: &str) -> Vec<String> {
    sql.split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("{s};"))
        .collect()
}

pub async fn ensure_lease(pool: &PgPool, name: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO repl_lease (name, holder, fence, lease_until)
         VALUES ($1, '', 0, '-infinity')
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(name)
    .execute(pool)
    .await
    .context("ensure lease")?;
    Ok(())
}

/// Maximum distance a peer-supplied stored fence may raise the lease fence in
/// one claim (D5, review H6).
pub const MAX_FENCE_JUMP: i64 = 1 << 20;

/// Highest lease fence allowed, leaving room so `fence + 1` never overflows
/// `i64::MAX` (D5, review H6).
pub const MAX_LEASE_FENCE: i64 = i64::MAX - 1;

/// Highest fence a raise from `current` may reach.
pub fn fence_ceiling(current: i64) -> i64 {
    current.saturating_add(MAX_FENCE_JUMP).min(MAX_LEASE_FENCE)
}

/// Checked target fence for raising `current` past `stored`. Fails when the
/// resulting fence would exceed `current + MAX_FENCE_JUMP` or `MAX_LEASE_FENCE`.
pub fn checked_fence_raise(current: i64, stored: i64) -> anyhow::Result<i64> {
    let ceiling = fence_ceiling(current);
    match current.max(stored).checked_add(1) {
        Some(next) if next <= ceiling => Ok(next),
        _ => anyhow::bail!(
            "refusing to raise lease fence from {current} past stored fence {stored} (ceiling {ceiling})"
        ),
    }
}

/// One statement. No row: someone else holds the lease.
pub async fn claim_lease(
    pool: &PgPool,
    name: &str,
    holder: &str,
    lease_secs: f64,
) -> anyhow::Result<Option<(i64, f64)>> {
    let row = sqlx::query_as::<_, (i64, f64)>(
        "UPDATE repl_lease
            SET fence = fence + CASE WHEN holder = $2 THEN 0 ELSE 1 END,
                holder = $2,
                lease_until = now() + make_interval(secs => $3)
          WHERE name = $1
            AND (holder = $2 OR (lease_until < now() AND fence < $4))
          RETURNING fence, EXTRACT(EPOCH FROM lease_until)::float8",
    )
    .bind(name)
    .bind(holder)
    .bind(lease_secs)
    .bind(MAX_LEASE_FENCE)
    .fetch_optional(pool)
    .await
    .context("claim lease")?;
    if row.is_none() {
        let cur = sqlx::query_scalar::<_, i64>("SELECT fence FROM repl_lease WHERE name = $1")
            .bind(name)
            .fetch_optional(pool)
            .await
            .context("check lease fence")?;
        if let Some(fence) = cur.filter(|&f| f >= MAX_LEASE_FENCE) {
            anyhow::bail!(
                "refusing to claim lease {name}: fence {fence} is at ceiling {MAX_LEASE_FENCE}"
            );
        }
    }
    Ok(row)
}

/// Raise this holder's fence past `stored`, a fence a copy already holds
/// (review L8: Postgres was restored from an older backup). Only while this
/// holder still holds `fence` and the lease. Returns the new fence and expiry.
pub async fn raise_fence(
    pool: &PgPool,
    name: &str,
    holder: &str,
    fence: i64,
    stored: i64,
) -> anyhow::Result<Option<(i64, f64)>> {
    let target = checked_fence_raise(fence, stored)?;
    let row = sqlx::query_as::<_, (i64, f64)>(
        "UPDATE repl_lease SET fence = $4
          WHERE name = $1 AND holder = $2 AND fence = $3 AND lease_until > now()
          RETURNING fence, EXTRACT(EPOCH FROM lease_until)::float8",
    )
    .bind(name)
    .bind(holder)
    .bind(fence)
    .bind(target)
    .fetch_optional(pool)
    .await
    .context("raise fence")?;
    Ok(row)
}

/// Take a free or expired build slot on `node_id` (review M8). `None` when
/// all `slots` are held.
pub async fn take_build_slot(
    pool: &PgPool,
    node_id: &str,
    slots: i32,
    holder: &str,
    token: i64,
    ttl_secs: f64,
) -> anyhow::Result<Option<i32>> {
    for slot in 0..slots.max(1) {
        let taken = sqlx::query_scalar::<_, i32>(
            "INSERT INTO repl_build (node_id, slot, holder, token, expires)
             VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5))
             ON CONFLICT (node_id, slot) DO UPDATE
                SET holder = EXCLUDED.holder, token = EXCLUDED.token, expires = EXCLUDED.expires
              WHERE repl_build.expires <= now()
             RETURNING slot",
        )
        .bind(node_id)
        .bind(slot)
        .bind(holder)
        .bind(token)
        .bind(ttl_secs)
        .fetch_optional(pool)
        .await
        .context("take build slot")?;
        if taken.is_some() {
            return Ok(taken);
        }
    }
    Ok(None)
}

/// Keep a held build slot. `false` when it is no longer this holder's.
pub async fn renew_build_slot(
    pool: &PgPool,
    node_id: &str,
    slot: i32,
    token: i64,
    ttl_secs: f64,
) -> anyhow::Result<bool> {
    let changed = sqlx::query(
        "UPDATE repl_build SET expires = now() + make_interval(secs => $4)
          WHERE node_id = $1 AND slot = $2 AND token = $3",
    )
    .bind(node_id)
    .bind(slot)
    .bind(token)
    .bind(ttl_secs)
    .execute(pool)
    .await
    .context("renew build slot")?
    .rows_affected();
    Ok(changed == 1)
}

/// Free a build slot this holder still has.
pub async fn release_build_slot(
    pool: &PgPool,
    node_id: &str,
    slot: i32,
    token: i64,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM repl_build WHERE node_id = $1 AND slot = $2 AND token = $3")
        .bind(node_id)
        .bind(slot)
        .bind(token)
        .execute(pool)
        .await
        .context("release build slot")?;
    Ok(())
}

/// Give the lease up at once: this holder took it back with a fence it does
/// not use (another holder had it in between). Only while it still holds
/// that fence.
pub async fn release_lease(
    pool: &PgPool,
    name: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE repl_lease SET lease_until = now() - interval '1 second'
          WHERE name = $1 AND holder = $2 AND fence = $3",
    )
    .bind(name)
    .bind(holder)
    .bind(fence)
    .execute(pool)
    .await
    .context("release lease")?;
    Ok(())
}

/// Order node ids numerically when they are non-negative integers fitting in
/// `i64` (up to 18 digits, matching the SQL `ORDER BY`), with non-numeric ids
/// sorted lexicographically after numeric ones.
pub(crate) fn cmp_node_id(a: &str, b: &str) -> std::cmp::Ordering {
    fn parse(id: &str) -> Option<i64> {
        if !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit()) {
            id.parse::<i64>().ok()
        } else {
            None
        }
    }
    match (parse(a), parse(b)) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.cmp(b)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

/// `(node_id, url, state)` of every node, in node order.
pub async fn load_nodes(pool: &PgPool) -> anyhow::Result<Vec<(String, String, String)>> {
    sqlx::query_as::<_, (String, String, String)>(
        "SELECT node_id, url, state FROM repl_node
          ORDER BY CASE WHEN node_id ~ '^[0-9]{1,18}$' THEN node_id::bigint END NULLS LAST, node_id",
    )
    .fetch_all(pool)
    .await
    .context("load nodes")
}

/// One `repl_node` row with its time in the current state.
#[derive(Debug, Clone)]
pub struct NodeRow {
    pub node_id: String,
    pub url: String,
    pub zone: String,
    pub weight: i32,
    pub state: String,
    /// Seconds since `state_at`, on Postgres's clock.
    pub age: f64,
}

/// Every node of `pool_name`, `removed` ones included.
pub async fn pool_nodes(pool: &PgPool, pool_name: &str) -> anyhow::Result<Vec<NodeRow>> {
    let rows = sqlx::query_as::<_, (String, String, String, i32, String, f64)>(
        "SELECT node_id, url, zone, weight, state,
                GREATEST(EXTRACT(EPOCH FROM now() - state_at), 0)::float8
           FROM repl_node WHERE pool = $1
          ORDER BY CASE WHEN node_id ~ '^[0-9]{1,18}$' THEN node_id::bigint END NULLS LAST, node_id",
    )
    .bind(pool_name)
    .fetch_all(pool)
    .await
    .context("pool nodes")?;
    Ok(rows
        .into_iter()
        .map(|(node_id, url, zone, weight, state, age)| NodeRow {
            node_id,
            url,
            zone,
            weight,
            state,
            age,
        })
        .collect())
}

/// Validate a `repl_node.url` scheme (`http`, `https`, `ws`, `wss`) and return
/// the health-probe mode it will use (`"http/plain"` or `"https/tls"`). The
/// URL's authority is sent as the `Host` header of an export or import, so a
/// control character or whitespace anywhere in it is refused (review M2).
pub(crate) fn validate_node_url(url: &str) -> anyhow::Result<&'static str> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        anyhow::bail!("invalid node url {url:?}: whitespace and control characters are refused");
    }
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

/// A node id is `[0-9]+`: it is part of every rebuilt database name
/// (`{set}__{node}__f{fence}`) and is ordered as a number (review M2).
pub(crate) fn validate_node_id(node_id: &str) -> anyhow::Result<()> {
    if node_id.is_empty() || !node_id.bytes().all(|b| b.is_ascii_digit()) {
        anyhow::bail!("invalid node id {node_id:?}: must be [0-9]+");
    }
    Ok(())
}

/// Join a node (step 12): its id is the next value of `repl_node_seq` that
/// has no row. Ids are never reused, so an id that already has a row is
/// skipped, not taken over. Returns the new id.
pub async fn join_node(
    pool: &PgPool,
    pool_name: &str,
    url: &str,
    zone: &str,
    weight: i32,
) -> anyhow::Result<String> {
    let probe = validate_node_url(url)?;
    for _ in 0..1000 {
        let id: i64 = sqlx::query_scalar("SELECT nextval('repl_node_seq')")
            .fetch_one(pool)
            .await
            .context("repl_node_seq")?;
        let id = id.to_string();
        validate_node_id(&id)?;
        let inserted = sqlx::query(
            "INSERT INTO repl_node (node_id, pool, url, zone, weight, state)
             VALUES ($1, $2, $3, $4, $5, 'up')
             ON CONFLICT (node_id) DO NOTHING",
        )
        .bind(&id)
        .bind(pool_name)
        .bind(url)
        .bind(zone)
        .bind(weight)
        .execute(pool)
        .await
        .context("join node")?
        .rows_affected();
        if inserted > 0 {
            eprintln!("surrealastic: node {id} ({url}) registered with {probe} probe");
            return Ok(id);
        }
    }
    anyhow::bail!("repl_node_seq: no free id in 1000 tries")
}

/// Insert a node with a chosen id. The id must be `[0-9]+` (review M2). An id
/// that already has a row, including a `removed` one, is refused: ids are
/// never reused.
pub async fn add_node(
    pool: &PgPool,
    node_id: &str,
    pool_name: &str,
    url: &str,
    zone: &str,
    weight: i32,
) -> anyhow::Result<()> {
    validate_node_id(node_id)?;
    let probe = validate_node_url(url)?;
    let inserted = sqlx::query(
        "INSERT INTO repl_node (node_id, pool, url, zone, weight, state)
         VALUES ($1, $2, $3, $4, $5, 'up')
         ON CONFLICT (node_id) DO NOTHING",
    )
    .bind(node_id)
    .bind(pool_name)
    .bind(url)
    .bind(zone)
    .bind(weight)
    .execute(pool)
    .await
    .context("add node")?
    .rows_affected();
    if inserted == 0 {
        anyhow::bail!("node id {node_id} already has a row; ids are never reused");
    }
    eprintln!("surrealastic: node {node_id} ({url}) registered with {probe} probe");
    Ok(())
}

/// Operator: start draining a node. Not a `removed` one.
pub async fn drain_node(pool: &PgPool, node_id: &str) -> anyhow::Result<bool> {
    let changed = sqlx::query(
        "UPDATE repl_node SET state = 'draining', state_at = now()
          WHERE node_id = $1 AND state NOT IN ('draining', 'removed')",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .context("drain node")?
    .rows_affected();
    Ok(changed > 0)
}

/// Operator, or the monitor for a drained node: the node is no longer a
/// member. The row stays, so its id is never handed out again.
pub async fn remove_node(pool: &PgPool, node_id: &str) -> anyhow::Result<bool> {
    let changed = sqlx::query(
        "UPDATE repl_node SET state = 'removed', state_at = now()
          WHERE node_id = $1 AND state <> 'removed'",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .context("remove node")?
    .rows_affected();
    Ok(changed > 0)
}

/// `draining` nodes that hold no copy. The monitor marks them `removed`.
pub async fn drained_nodes(pool: &PgPool) -> anyhow::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT n.node_id FROM repl_node n
          WHERE n.state = 'draining'
            AND NOT EXISTS (SELECT 1 FROM repl_copy c WHERE c.node_id = n.node_id)",
    )
    .fetch_all(pool)
    .await
    .context("drained nodes")
}

/// Lock `repl_lease` for share while `holder` still holds `lease` at `fence`
/// and the lease has not expired. A concurrent `claim_lease` either waits for
/// this transaction or commits first so this check returns `false`.
async fn lock_lease(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    let held = sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM repl_lease AS l
          WHERE l.name = $1 AND l.holder = $2 AND l.fence = $3 AND l.lease_until > now()
         FOR SHARE OF l",
    )
    .bind(lease)
    .bind(holder)
    .bind(fence)
    .fetch_optional(&mut **tx)
    .await
    .context("lock lease")?;
    Ok(held.is_some())
}

/// Add a `joining` copy row while `holder` holds `lease` at `fence`.
/// Nothing when the lease moved or the copy already has a row.
pub async fn add_joining_copy(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await.context("add joining copy begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(false);
    }
    let inserted = sqlx::query(
        "INSERT INTO repl_copy (set_id, node_id, state, applied_lsn)
         VALUES ($1, $2, 'joining', 0)
         ON CONFLICT (set_id, node_id) DO NOTHING",
    )
    .bind(set_id)
    .bind(node_id)
    .execute(&mut *tx)
    .await
    .context("add joining copy")?
    .rows_affected();
    tx.commit().await.context("add joining copy commit")?;
    Ok(inserted > 0)
}

/// Remove one copy row while `holder` holds `lease` at `fence`, never the set's last one.
///
/// The set's copy rows are locked first, in `node_id` order (scale-audit M21).
/// The count used to run inside the delete's own statement: under `READ COMMITTED`
/// two removals of different copies each saw 2, each deleted its row and both
/// committed, leaving the set with none. Now the second waits for the first on
/// the locked rows, and its count, a new snapshot, sees the first's delete.
pub async fn remove_copy_row(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await.context("remove copy row begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(false);
    }
    // Every copy row of the set, locked in `node_id` order: two removals wait
    // on the same first row, so the second counts after the first commits.
    sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM repl_copy WHERE set_id = $1 ORDER BY node_id FOR UPDATE",
    )
    .bind(set_id)
    .fetch_all(&mut *tx)
    .await
    .context("lock copy rows")?;
    let copies: i64 = sqlx::query_scalar("SELECT count(*) FROM repl_copy WHERE set_id = $1")
        .bind(set_id)
        .fetch_one(&mut *tx)
        .await
        .context("count copies")?;
    if copies <= 1 {
        tx.rollback().await.ok();
        return Ok(false);
    }
    let removed = sqlx::query("DELETE FROM repl_copy WHERE set_id = $1 AND node_id = $2")
        .bind(set_id)
        .bind(node_id)
        .execute(&mut *tx)
        .await
        .context("remove copy row")?
        .rows_affected();
    tx.commit().await.context("remove copy row commit")?;
    Ok(removed > 0)
}

/// `(node_id, state, seconds since state_at)` of every node. The age comes
/// from Postgres's clock, so every process measures the same time in a state.
pub async fn load_node_ages(pool: &PgPool) -> anyhow::Result<Vec<(String, String, f64)>> {
    sqlx::query_as::<_, (String, String, f64)>(
        "SELECT node_id, state, GREATEST(EXTRACT(EPOCH FROM now() - state_at), 0)::float8
           FROM repl_node
          ORDER BY CASE WHEN node_id ~ '^[0-9]{1,18}$' THEN node_id::bigint END NULLS LAST, node_id",
    )
    .fetch_all(pool)
    .await
    .context("load node ages")
}

/// `(namespace, database)` of one copy on `node_id`: the database the monitor
/// reads `_repl:state` from. `None` when the node holds no copy. An `in_sync`
/// copy's when the node has one, else the copy first in `set_id` order
/// (scale-audit L19): the missing database of a `joining` or a leaving copy
/// then hides no live database from the probe.
pub async fn node_database(
    pool: &PgPool,
    node_id: &str,
) -> anyhow::Result<Option<(String, String)>> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT s.namespace, COALESCE(c.database, s.database)
           FROM repl_copy c JOIN repl_set s ON s.set_id = c.set_id
          WHERE c.node_id = $1
          ORDER BY (c.state <> 'in_sync'), c.set_id
          LIMIT 1",
    )
    .bind(node_id)
    .fetch_optional(pool)
    .await
    .context("node database")
}

/// Move a node from `from` to `to`, only while `holder` holds lease `lease` at
/// `fence`. The statement trigger sends `NOTIFY repl_map`. `false`: the lease
/// moved, or the state already changed (an operator set `draining`).
pub async fn set_node_state(
    pool: &PgPool,
    node_id: &str,
    from: &str,
    to: &str,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    let changed = sqlx::query(
        "UPDATE repl_node SET state = $3, state_at = now()
          WHERE node_id = $1 AND state = $2
            AND EXISTS (SELECT 1 FROM repl_lease
                         WHERE name = $4 AND holder = $5 AND fence = $6
                           AND lease_until > now())",
    )
    .bind(node_id)
    .bind(from)
    .bind(to)
    .bind(lease)
    .bind(holder)
    .bind(fence)
    .execute(pool)
    .await
    .context("set node state")?
    .rows_affected();
    Ok(changed > 0)
}

/// Store a copy's position from the position sweep, only while `holder` still
/// holds the set's lease at `fence`. `false` when nothing changed.
#[allow(dead_code)]
pub async fn set_copy_position(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    applied: i64,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await.context("set copy position begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE repl_copy SET applied_lsn = $3
          WHERE set_id = $1 AND node_id = $2 AND applied_lsn <> $3",
    )
    .bind(set_id)
    .bind(node_id)
    .bind(applied)
    .execute(&mut *tx)
    .await
    .context("set copy position")?
    .rows_affected();
    tx.commit().await.context("set copy position commit")?;
    Ok(changed > 0)
}

/// Store multiple copies' positions for one set in a single batched UPDATE,
/// only while `holder` still holds the set's lease at `fence`. The rows the
/// UPDATE can change are locked first in `node_id` order, the order
/// `remove_copy_row` locks a set's rows in. Returns the number of rows updated.
pub async fn set_copy_positions(
    pool: &PgPool,
    set_id: &str,
    updates: &[(String, i64)],
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<usize> {
    if updates.is_empty() {
        return Ok(0);
    }
    let mut tx = pool.begin().await.context("set copy positions begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(0);
    }
    let node_ids: Vec<&str> = updates.iter().map(|(n, _)| n.as_str()).collect();
    let applied: Vec<i64> = updates.iter().map(|(_, a)| *a).collect();
    // The listed rows, locked in `node_id` order before the UPDATE (scale-audit
    // M21F). The UPDATE alone locked them as its plan visited them: in the
    // list's order when `unnest` leads the join, in the table's physical order
    // when a scan of `repl_copy` leads. A removal locks the set's rows in
    // `node_id` order, so a sweep holding one row and waiting for another
    // could meet a removal holding that one and waiting for the first: a lock
    // cycle, which Postgres breaks by aborting one of the two. The UPDATE
    // reaches no other row of the set (a copy row inserted in between is
    // taken last, after these).
    sqlx::query_scalar::<_, i32>(
        "SELECT 1 FROM repl_copy
          WHERE set_id = $1 AND node_id = ANY($2)
          ORDER BY node_id FOR UPDATE",
    )
    .bind(set_id)
    .bind(&node_ids)
    .fetch_all(&mut *tx)
    .await
    .context("lock copy rows")?;
    let changed = sqlx::query(
        "UPDATE repl_copy c
            SET applied_lsn = u.applied_lsn
           FROM unnest($2::text[], $3::bigint[]) AS u(node_id, applied_lsn)
          WHERE c.set_id = $1
            AND c.node_id = u.node_id
            AND c.applied_lsn <> u.applied_lsn",
    )
    .bind(set_id)
    .bind(&node_ids)
    .bind(&applied)
    .execute(&mut *tx)
    .await
    .context("set copy positions")?
    .rows_affected();
    tx.commit().await.context("set copy positions commit")?;
    Ok(changed as usize)
}

/// Worst health over every set of `pool_name` (`graph` or `search`), in one
/// query: each set's `copies`, `ack`, its in-sync copies on `up` nodes (the
/// same count as `health_of`), and whether a copy parked a body. Green when
/// the pool has no set.
pub async fn pool_health(pool: &PgPool, pool_name: &str) -> anyhow::Result<Health> {
    let rows = sqlx::query_as::<_, (i32, i32, i64, i64)>(
        "SELECT s.copies, s.ack,
                COUNT(*) FILTER (WHERE c.state = 'in_sync' AND n.state = 'up'),
                COUNT(*) FILTER (WHERE c.reason = $2)
           FROM repl_set s
           LEFT JOIN repl_copy c ON c.set_id = s.set_id
           LEFT JOIN repl_node n ON n.node_id = c.node_id
          WHERE s.pool = $1
          GROUP BY s.set_id, s.copies, s.ack",
    )
    .bind(pool_name)
    .bind(PARKED)
    .fetch_all(pool)
    .await
    .context("pool health")?;
    Ok(worst_health(rows.into_iter().map(
        |(copies, ack, in_sync_on_up, parked)| {
            crate::place::parked_health(
                crate::place::set_health(copies as u32, ack as u32, in_sync_on_up as u32),
                parked > 0,
            )
        },
    )))
}

/// Red over yellow over green. Green for none.
pub(crate) fn worst_health(all: impl IntoIterator<Item = Health>) -> Health {
    all.into_iter()
        .fold(Health::Green, |worst, health| match (worst, health) {
            (Health::Red, _) | (_, Health::Red) => Health::Red,
            (Health::Yellow, _) | (_, Health::Yellow) => Health::Yellow,
            _ => Health::Green,
        })
}

#[derive(Debug, Clone)]
pub struct SetRow {
    pub set_id: String,
    pub pool: String,
    pub namespace: String,
    pub database: String,
    pub copies: i32,
    pub ack: i32,
    pub lease: String,
}

pub(crate) fn validate_set(row: &SetRow) -> anyhow::Result<()> {
    if row.copies < 1 {
        anyhow::bail!(
            "set {} has invalid copies {} (must be >= 1)",
            row.set_id,
            row.copies
        );
    }
    if row.ack < 1 || row.ack > row.copies.max(1) {
        anyhow::bail!(
            "set {} has invalid ack {} for copies {} (must be in 1..={})",
            row.set_id,
            row.ack,
            row.copies,
            row.copies.max(1)
        );
    }
    Ok(())
}

pub async fn load_set(pool: &PgPool, set_id: &str) -> anyhow::Result<SetRow> {
    let row = sqlx::query_as::<_, (String, String, String, String, i32, i32, String)>(
        "SELECT set_id, pool, namespace, database, copies, ack, lease
         FROM repl_set WHERE set_id = $1",
    )
    .bind(set_id)
    .fetch_optional(pool)
    .await
    .context("load set")?
    .map(
        |(set_id, pool, namespace, database, copies, ack, lease)| SetRow {
            set_id,
            pool,
            namespace,
            database,
            copies,
            ack,
            lease,
        },
    )
    .context("unknown set")?;
    validate_set(&row)?;
    Ok(row)
}

#[derive(Debug, Clone)]
pub struct CopyRow {
    pub node_id: String,
    pub url: String,
    pub node_state: String,
    pub state: String,
    pub applied_lsn: i64,
    /// Database this copy serves. `repl_set.database` when the column is NULL.
    pub database: String,
    /// Why a `failed` copy failed (`divergent`, `version`, `refused_again`,
    /// `survivor`), or `parked` on an in-sync copy of a set that parked a
    /// body every copy refused (scale-audit M7, D6).
    pub reason: Option<String>,
}

pub async fn load_copies(pool: &PgPool, set_id: &str) -> anyhow::Result<Vec<CopyRow>> {
    let rows = sqlx::query_as::<_, (String, String, String, String, i64, String, Option<String>)>(
        "SELECT c.node_id, n.url, n.state, c.state, c.applied_lsn,
                COALESCE(c.database, s.database), c.reason
         FROM repl_copy c
         JOIN repl_node n ON n.node_id = c.node_id
         JOIN repl_set s ON s.set_id = c.set_id
         WHERE c.set_id = $1
         ORDER BY CASE WHEN c.node_id ~ '^[0-9]{1,18}$' THEN c.node_id::bigint END NULLS LAST, c.node_id",
    )
    .bind(set_id)
    .fetch_all(pool)
    .await
    .context("load copies")?;
    Ok(rows
        .into_iter()
        .map(
            |(node_id, url, node_state, state, applied_lsn, database, reason)| CopyRow {
                node_id,
                url,
                node_state,
                state,
                applied_lsn,
                database,
                reason,
            },
        )
        .collect())
}

/// Why a copy is `failed` (review D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    /// Its log or rows disagree with the reference. The next writer refills
    /// a shard copy and snapshots any other copy.
    Divergent,
    /// It runs another engine version than the copy that committed.
    Version,
    /// It refused the same entry again after it was rebuilt.
    RefusedAgain,
    /// It holds history from before its commit set restarted from lsn 0
    /// (review D8): a copy outside the read set of a restarted claim that
    /// answered with data. Never rebuilt, never written to, never a source,
    /// until an operator exports it.
    Survivor,
}

impl FailReason {
    pub fn as_str(self) -> &'static str {
        match self {
            FailReason::Divergent => "divergent",
            FailReason::Version => "version",
            FailReason::RefusedAgain => "refused_again",
            FailReason::Survivor => "survivor",
        }
    }
}

/// `repl_copy.reason` of every copy of a shard set that parked a body every
/// copy refused (scale-audit M7, D6). The copies stay `in_sync`: the body is
/// bad, not the copy. The set reads yellow while a copy carries it.
pub(crate) const PARKED: &str = "parked";

/// `repl_copy.reason` of a copy that refused the same body again after its
/// rebuild (divergence.md step 5). Placement counts it as absent once
/// `REPL_REALLOCATE_DELAY_MS` passed, and a claim rebuilds it once its version
/// matches an in-sync copy's again (scale-audit M8).
pub(crate) const REFUSED_AGAIN: &str = "refused_again";

/// `failed`, with the reason, only while `holder` holds `lease` at `fence`.
/// Writes only when the state or the reason changes.
pub async fn fail_copy(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    reason: FailReason,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    #[cfg(feature = "fault")]
    COPY_STATE_WRITES.fetch_add(1, Ordering::Relaxed);
    let mut tx = pool.begin().await.context("fail copy begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE repl_copy SET state = 'failed', reason = $3
          WHERE set_id = $1 AND node_id = $2
            AND (state <> 'failed' OR reason IS DISTINCT FROM $3)",
    )
    .bind(set_id)
    .bind(node_id)
    .bind(reason.as_str())
    .execute(&mut *tx)
    .await
    .context("fail copy")?
    .rows_affected();
    tx.commit().await.context("fail copy commit")?;
    Ok(changed > 0)
}

#[cfg(feature = "fault")]
pub async fn fail_copy_unfenced(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    reason: FailReason,
) -> anyhow::Result<bool> {
    let changed = sqlx::query(
        "UPDATE repl_copy SET state = 'failed', reason = $3
          WHERE set_id = $1 AND node_id = $2
            AND (state <> 'failed' OR reason IS DISTINCT FROM $3)",
    )
    .bind(set_id)
    .bind(node_id)
    .bind(reason.as_str())
    .execute(pool)
    .await
    .context("fail copy unfenced")?
    .rows_affected();
    Ok(changed > 0)
}

/// Writes `repl_copy` only when `state` changes and `holder` holds `lease` at
/// `fence`. Positions stay on the copy. A copy that leaves `failed` loses its
/// reason. `parked` stays across a state change (scale-audit M7, D6): it is
/// the set's condition, not the copy's.
pub async fn set_copy_state(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    state: &str,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    #[cfg(feature = "fault")]
    {
        COPY_STATE_WRITES.fetch_add(1, Ordering::Relaxed);
        if take_copy_state_failure() {
            anyhow::bail!("injected copy state failure");
        }
    }
    let mut tx = pool.begin().await.context("set copy state begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE repl_copy SET state = $3,
                reason = CASE WHEN reason = $4 AND $3 <> 'failed' THEN reason ELSE NULL END
          WHERE set_id = $1 AND node_id = $2 AND state <> $3",
    )
    .bind(set_id)
    .bind(node_id)
    .bind(state)
    .bind(PARKED)
    .execute(&mut *tx)
    .await
    .context("set copy state")?
    .rows_affected();
    tx.commit().await.context("set copy state commit")?;
    Ok(changed > 0)
}

/// `parked` on every copy of `set_id` (`parked`), or off again: the shard
/// parked, or landed again, a body every copy refused (scale-audit M7, D6).
/// The copies keep their state. A `failed` copy keeps the reason of its
/// failure. Writes only when a row changes and `holder` holds `lease` at
/// `fence`.
pub async fn park_set(
    pool: &PgPool,
    set_id: &str,
    parked: bool,
    lease: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await.context("park set begin")?;
    if !lock_lease(&mut tx, lease, holder, fence).await? {
        tx.rollback().await.ok();
        return Ok(0);
    }
    let changed = sqlx::query(if parked {
        "UPDATE repl_copy SET reason = $2
          WHERE set_id = $1 AND state <> 'failed' AND reason IS DISTINCT FROM $2"
    } else {
        "UPDATE repl_copy SET reason = NULL
          WHERE set_id = $1 AND reason = $2"
    })
    .bind(set_id)
    .bind(PARKED)
    .execute(&mut *tx)
    .await
    .context("park set")?
    .rows_affected();
    tx.commit().await.context("park set commit")?;
    Ok(changed as usize)
}

/// Point `node` at `database` only while `holder` still owns `fence` and the
/// lease has not expired. Zero rows means the lease moved: the caller drops
/// the new database and leaves the live one in place.
pub async fn switch_copy_database(
    pool: &PgPool,
    set_id: &str,
    node_id: &str,
    database: &str,
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    switch_copy_databases(
        pool,
        set_id,
        &[(node_id.to_string(), database.to_string())],
        holder,
        fence,
    )
    .await
}

/// Point every `(node, database)` pair at its database in one transaction,
/// or none of them. The lease row is locked for share first, so a claim that
/// raises the fence waits for this switch, or this switch sees the new holder
/// and changes nothing.
pub async fn switch_copy_databases(
    pool: &PgPool,
    set_id: &str,
    targets: &[(String, String)],
    holder: &str,
    fence: i64,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await.context("switch begin")?;
    let held = sqlx::query_scalar::<_, i32>(
        "SELECT 1
         FROM repl_set AS s
         JOIN repl_lease AS l ON l.name = s.lease
         WHERE s.set_id = $1
           AND l.holder = $2
           AND l.fence = $3
           AND l.lease_until > now()
         FOR SHARE OF l",
    )
    .bind(set_id)
    .bind(holder)
    .bind(fence)
    .fetch_optional(&mut *tx)
    .await
    .context("switch lease")?;
    if held.is_none() {
        tx.rollback().await.ok();
        return Ok(false);
    }
    let mut changed = 0;
    for (node_id, database) in targets {
        changed +=
            sqlx::query("UPDATE repl_copy SET database = $3 WHERE set_id = $1 AND node_id = $2")
                .bind(set_id)
                .bind(node_id)
                .bind(database)
                .execute(&mut *tx)
                .await
                .context("switch copy database")?
                .rows_affected();
    }
    if changed != targets.len() as u64 {
        tx.rollback().await.ok();
        return Ok(false);
    }
    tx.commit().await.context("switch commit")?;
    Ok(true)
}

/// Database `node` serves for the set whose `repl_set.database` is `set_database`.
pub async fn live_database(
    pool: &PgPool,
    node_id: &str,
    set_database: &str,
) -> anyhow::Result<Option<String>> {
    let name = sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(c.database, s.database)
         FROM repl_copy c
         JOIN repl_set s ON s.set_id = c.set_id
         WHERE c.node_id = $1 AND s.database = $2
         LIMIT 1",
    )
    .bind(node_id)
    .bind(set_database)
    .fetch_optional(pool)
    .await
    .context("live database")?;
    Ok(name)
}

/// Test hook: Postgres round trips `set_copy_state` has made in this process.
#[cfg(feature = "fault")]
pub fn copy_state_writes() -> u64 {
    COPY_STATE_WRITES.load(Ordering::Relaxed)
}

pub async fn copy_fingerprint(pool: &PgPool, set_id: &str) -> anyhow::Result<Vec<String>> {
    let rows = sqlx::query_as::<_, (String, String, i64, String)>(
        "SELECT node_id, state, applied_lsn, xmin::text
         FROM repl_copy WHERE set_id = $1
         ORDER BY CASE WHEN node_id ~ '^[0-9]{1,18}$' THEN node_id::bigint END NULLS LAST, node_id",
    )
    .bind(set_id)
    .fetch_all(pool)
    .await
    .context("copy fingerprint")?;
    Ok(rows
        .into_iter()
        .map(|(n, s, l, x)| format!("{n}:{s}:{l}:{x}"))
        .collect())
}

/// Compact fingerprint of the routing map (`repl_set`, `repl_copy`, `repl_node`,
/// `layout_db`) excluding `applied_lsn` and `state_at`, so `Router::refresh`
/// can skip a full 3-query map reload when nothing routing-relevant changed.
pub async fn map_fingerprint(pool: &PgPool) -> anyhow::Result<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT
            COALESCE((SELECT string_agg(set_id || ':' || copies || ':' || ack || ':' || database, ',' ORDER BY set_id) FROM repl_set), '') || '|' ||
            COALESCE((SELECT string_agg(set_id || ':' || node_id || ':' || state || ':' || COALESCE(database, '') || ':' || COALESCE(reason, ''), ',' ORDER BY set_id, node_id) FROM repl_copy), '') || '|' ||
            COALESCE((SELECT string_agg(node_id || ':' || url || ':' || state, ',' ORDER BY node_id) FROM repl_node), '') || '|' ||
            COALESCE((SELECT string_agg(db_id || ':' || epoch || ':' || shard_count || ':' || COALESCE(shard_count_next::text, '') || ':' || replica_count || ':' || shard_ack, ',' ORDER BY db_id) FROM layout_db), '')",
    )
    .fetch_one(pool)
    .await
    .context("map fingerprint")
}

#[derive(Debug, Clone)]
pub struct LayoutRow {
    pub db_id: String,
    pub commit_set: String,
    pub epoch: i32,
    pub shard_count: i32,
    pub shard_count_next: Option<i32>,
    pub replica_count: i32,
    pub shard_ack: i32,
}

pub(crate) fn validate_layout(row: &LayoutRow) -> anyhow::Result<()> {
    if row.shard_count < 1 {
        anyhow::bail!(
            "layout {} has invalid shard_count {} (must be >= 1)",
            row.db_id,
            row.shard_count
        );
    }
    if let Some(next) = row.shard_count_next {
        if next < 1 {
            anyhow::bail!(
                "layout {} has invalid shard_count_next {} (must be >= 1)",
                row.db_id,
                next
            );
        }
    }
    Ok(())
}

pub async fn upsert_layout(pool: &PgPool, row: &LayoutRow) -> anyhow::Result<()> {
    validate_layout(row)?;
    sqlx::query(
        "INSERT INTO layout_db
            (db_id, commit_set, epoch, shard_count, shard_count_next, replica_count, shard_ack)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (db_id) DO UPDATE SET
            commit_set = EXCLUDED.commit_set,
            epoch = EXCLUDED.epoch,
            shard_count = EXCLUDED.shard_count,
            shard_count_next = EXCLUDED.shard_count_next,
            replica_count = EXCLUDED.replica_count,
            shard_ack = EXCLUDED.shard_ack",
    )
    .bind(&row.db_id)
    .bind(&row.commit_set)
    .bind(row.epoch)
    .bind(row.shard_count)
    .bind(row.shard_count_next)
    .bind(row.replica_count)
    .bind(row.shard_ack)
    .execute(pool)
    .await
    .context("upsert layout")?;
    Ok(())
}

/// Move the layout to epoch `to`, only while it is still at `from` (review H7).
pub async fn set_layout_epoch(
    pool: &PgPool,
    db_id: &str,
    from: i32,
    to: i32,
) -> anyhow::Result<bool> {
    let changed = sqlx::query("UPDATE layout_db SET epoch = $3 WHERE db_id = $1 AND epoch = $2")
        .bind(db_id)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await
        .context("set layout epoch")?
        .rows_affected();
    Ok(changed == 1)
}

/// Every set id that starts with `{db_id}:` (the commit set and the shard
/// sets of every epoch).
pub async fn layout_sets(pool: &PgPool, db_id: &str) -> anyhow::Result<Vec<String>> {
    let prefix = format!("{db_id}:");
    let ids = sqlx::query_scalar::<_, String>(
        "SELECT set_id FROM repl_set WHERE left(set_id, length($1)) = $1 ORDER BY set_id",
    )
    .bind(&prefix)
    .fetch_all(pool)
    .await
    .context("layout sets")?;
    Ok(ids)
}

/// Forget one copy of a set whose databases are gone, and the set once it
/// has no copy left.
pub async fn drop_copy_row(pool: &PgPool, set_id: &str, node_id: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM repl_copy WHERE set_id = $1 AND node_id = $2")
        .bind(set_id)
        .bind(node_id)
        .execute(pool)
        .await
        .context("drop copy row")?;
    sqlx::query(
        "DELETE FROM repl_set s
          WHERE s.set_id = $1
            AND NOT EXISTS (SELECT 1 FROM repl_copy c WHERE c.set_id = s.set_id)",
    )
    .bind(set_id)
    .execute(pool)
    .await
    .context("drop set row")?;
    Ok(())
}

pub async fn load_layout(pool: &PgPool, db_id: &str) -> anyhow::Result<LayoutRow> {
    let row = sqlx::query_as::<_, (String, String, i32, i32, Option<i32>, i32, i32)>(
        "SELECT db_id, commit_set, epoch, shard_count, shard_count_next, replica_count, shard_ack
         FROM layout_db WHERE db_id = $1",
    )
    .bind(db_id)
    .fetch_optional(pool)
    .await
    .context("load layout")?
    .map(
        |(db_id, commit_set, epoch, shard_count, shard_count_next, replica_count, shard_ack)| {
            LayoutRow {
                db_id,
                commit_set,
                epoch,
                shard_count,
                shard_count_next,
                replica_count,
                shard_ack,
            }
        },
    )
    .context("unknown layout")?;
    validate_layout(&row)?;
    Ok(row)
}

pub fn health_of(set: &SetRow, copies: &[CopyRow]) -> Health {
    let in_sync_on_up = copies
        .iter()
        .filter(|c| c.state == "in_sync" && c.node_state == "up")
        .count() as u32;
    let parked = copies.iter().any(|c| c.reason.as_deref() == Some(PARKED));
    crate::place::parked_health(
        crate::place::set_health(set.copies as u32, set.ack as u32, in_sync_on_up),
        parked,
    )
}

#[cfg(test)]
mod health_tests {
    use super::{cmp_node_id, validate_layout, validate_set, worst_health, LayoutRow, SetRow};
    use crate::place::Health;

    #[test]
    fn node_id_order_is_numeric_then_lexical() {
        let mut ids = ["n_beta", "10", "2", "n_alpha", "1", "100"];
        ids.sort_by(|a, b| cmp_node_id(a, b));
        assert_eq!(ids, ["1", "2", "10", "100", "n_alpha", "n_beta"]);
    }

    #[test]
    fn worst_wins() {
        assert_eq!(worst_health([]), Health::Green);
        assert_eq!(worst_health([Health::Green, Health::Green]), Health::Green);
        assert_eq!(
            worst_health([Health::Green, Health::Yellow]),
            Health::Yellow
        );
        assert_eq!(
            worst_health([Health::Red, Health::Yellow, Health::Green]),
            Health::Red
        );
        assert_eq!(worst_health([Health::Yellow, Health::Red]), Health::Red);
    }

    #[test]
    fn validate_set_rejects_degenerate_rows() {
        let base = SetRow {
            set_id: "s1".into(),
            pool: "graph".into(),
            namespace: "ns".into(),
            database: "db".into(),
            copies: 3,
            ack: 2,
            lease: "l1".into(),
        };
        assert!(validate_set(&base).is_ok());

        let mut bad = base.clone();
        bad.ack = 0;
        let err = validate_set(&bad).unwrap_err().to_string();
        assert!(err.contains("s1") && err.contains("ack 0"), "{err}");

        bad.ack = -1;
        assert!(validate_set(&bad).is_err());

        bad.ack = 4;
        let err = validate_set(&bad).unwrap_err().to_string();
        assert!(err.contains("s1") && err.contains("ack 4"), "{err}");

        bad.copies = 0;
        bad.ack = 1;
        let err = validate_set(&bad).unwrap_err().to_string();
        assert!(err.contains("s1") && err.contains("copies 0"), "{err}");
    }

    #[test]
    fn validate_layout_rejects_degenerate_rows() {
        let base = LayoutRow {
            db_id: "d1".into(),
            commit_set: "c1".into(),
            epoch: 1,
            shard_count: 2,
            shard_count_next: Some(4),
            replica_count: 1,
            shard_ack: 1,
        };
        assert!(validate_layout(&base).is_ok());

        let mut bad = base.clone();
        bad.shard_count = 0;
        let err = validate_layout(&bad).unwrap_err().to_string();
        assert!(err.contains("d1") && err.contains("shard_count 0"), "{err}");

        bad.shard_count = -1;
        assert!(validate_layout(&bad).is_err());

        bad.shard_count = 2;
        bad.shard_count_next = Some(0);
        let err = validate_layout(&bad).unwrap_err().to_string();
        assert!(
            err.contains("d1") && err.contains("shard_count_next 0"),
            "{err}"
        );
    }

    #[test]
    fn fence_ceiling_bounds_jumps_and_i64_max() {
        let cur = 10;
        let ceil = cur + super::MAX_FENCE_JUMP;
        assert_eq!(super::fence_ceiling(cur), ceil);
        // Just below, at, and just above `current + (1 << 20)`.
        assert_eq!(super::checked_fence_raise(cur, ceil - 2).unwrap(), ceil - 1);
        assert_eq!(super::checked_fence_raise(cur, ceil - 1).unwrap(), ceil);
        assert!(super::checked_fence_raise(cur, ceil).is_err());

        // Near `i64::MAX - 1`: just below, at, just above, and `i64::MAX`.
        let near = i64::MAX - 10;
        assert_eq!(super::fence_ceiling(near), i64::MAX - 1);
        assert_eq!(
            super::checked_fence_raise(near, i64::MAX - 3).unwrap(),
            i64::MAX - 2
        );
        assert_eq!(
            super::checked_fence_raise(near, i64::MAX - 2).unwrap(),
            i64::MAX - 1
        );
        assert!(super::checked_fence_raise(near, i64::MAX - 1).is_err());
        assert!(super::checked_fence_raise(near, i64::MAX).is_err());
        assert!(super::checked_fence_raise(i64::MAX - 1, i64::MAX - 1).is_err());
    }

    #[test]
    fn validate_node_url_schemes() {
        assert_eq!(
            super::validate_node_url("http://127.0.0.1:8000").unwrap(),
            "http/plain"
        );
        assert_eq!(
            super::validate_node_url("ws://node-1:8000").unwrap(),
            "http/plain"
        );
        assert_eq!(
            super::validate_node_url("https://10.0.0.5:8000").unwrap(),
            "https/tls"
        );
        assert_eq!(
            super::validate_node_url("wss://graph-1:8000").unwrap(),
            "https/tls"
        );
        assert!(super::validate_node_url("127.0.0.1:8000").is_err());
        assert!(super::validate_node_url("ftp://node-1:8000").is_err());
    }

    /// Review M2: a node id is `[0-9]+`; anything that could end a SurrealQL
    /// `⟨…⟩` identifier or an HTTP header is refused.
    #[test]
    fn validate_node_id_is_digits_only() {
        for ok in ["0", "3", "42", "9223372036854775807"] {
            assert!(super::validate_node_id(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "3⟩; REMOVE DATABASE ⟨x",
            "3\r\nX-Injected: 1",
            "n28732",
            "a",
            "-1",
            "3a",
            "3 4",
            "٣",
        ] {
            assert!(super::validate_node_id(bad).is_err(), "{bad:?}");
        }
    }

    /// Review M2: a node URL's authority becomes the `Host` header, so a
    /// control character in it is refused before the scheme is even read.
    #[test]
    fn validate_node_url_refuses_control_characters() {
        assert!(super::validate_node_url("http://ho\r\nst:8000").is_err());
        assert!(super::validate_node_url("http://127.0.0.1:8000\n").is_err());
        assert!(super::validate_node_url("http://127.0.0.1:8000 x").is_err());
        assert!(super::validate_node_url("http://127.0.0.1:8000").is_ok());
    }
}

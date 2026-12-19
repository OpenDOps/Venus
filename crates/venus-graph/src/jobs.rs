//! `graph_jobs`: one row per wiki, claimed while this process holds `writer:{ws}`.
//! The sidecar inserts the row. This process claims it. Hub does neither.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::Context;
use sqlx::PgPool;
use surrealastic::{Cluster, Layout};

use crate::lease_name;
use crate::project::{open_writer, project, Doc};

/// Same columns the sidecar creates on flush. Hub `schema.sql` does not.
pub const GRAPH_JOBS_DDL: &str = "
CREATE TABLE IF NOT EXISTS graph_jobs (
    workspace_id UUID PRIMARY KEY,
    wiki_sha TEXT NOT NULL,
    dirty_doc_ids TEXT[] NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'failed')),
    owner TEXT,
    claimed_at TIMESTAMPTZ,
    fence BIGINT,
    attempts INT NOT NULL DEFAULT 0,
    last_error TEXT
)";

/// A job that fails this many times on an error `repeats` does not know
/// marks its row `failed` (review M6): another claim would fail the same
/// way. The next flush makes the row `pending` again with the count at 0,
/// and an operator resets it the same way.
pub const MAX_ATTEMPTS: i32 = 10;

/// A pending row claimed by the holder of `writer:{workspace_id}`.
#[derive(Debug, Clone)]
pub struct GraphJob {
    pub workspace_id: String,
    pub wiki_sha: String,
    pub dirty_doc_ids: Vec<String>,
    pub fence: i64,
    /// Claims of this row since it was last `pending` from a flush, this one included.
    pub attempts: i32,
}

pub async fn ensure_graph_jobs(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::raw_sql(GRAPH_JOBS_DDL)
        .execute(pool)
        .await
        .context("graph_jobs table")?;
    Ok(())
}

/// `SKIP LOCKED` claim of the pending row. `None` when this holder does not
/// have `writer:{ws}`, or a holder that still has that lease has the row.
/// A claim by a holder whose lease is gone (it died, or the lease moved) is
/// taken over: `owner` becomes this holder and `fence` this lease's fence.
/// A `failed` row is not claimed until the next flush or an operator resets
/// it. The table itself is `serve`'s to create, once.
pub async fn claim_job(
    pool: &PgPool,
    workspace_id: &str,
    holder: &str,
) -> anyhow::Result<Option<GraphJob>> {
    claim(pool, workspace_id, holder, false).await
}

/// The claim of `serve`'s loop, which has no documents to project: the
/// pending row only when it names no doc (`dirty_doc_ids` is empty). A row
/// that names docs, whether a flush's or a re-queued tail's, is left
/// `pending` and unclaimed for a holder that projects them (scale-audit M22,
/// D16): `record_sha` would delete it with its docs unprojected. `None` for
/// such a row, as for no row at all.
pub async fn claim_sha_job(
    pool: &PgPool,
    workspace_id: &str,
    holder: &str,
) -> anyhow::Result<Option<GraphJob>> {
    claim(pool, workspace_id, holder, true).await
}

/// [`claim_job`] over every pending row, [`claim_sha_job`] over the ones that
/// name no doc (`no_docs`).
async fn claim(
    pool: &PgPool,
    workspace_id: &str,
    holder: &str,
    no_docs: bool,
) -> anyhow::Result<Option<GraphJob>> {
    let named_docs = if no_docs {
        "AND cardinality(g.dirty_doc_ids) = 0"
    } else {
        ""
    };
    let job = sqlx::query_as::<_, (String, String, Vec<String>, i64, i32)>(&format!(
        "WITH lease AS (
           SELECT fence FROM repl_lease
           WHERE name = $1 AND holder = $2 AND lease_until > now()
         ),
         picked AS (
           SELECT g.workspace_id
           FROM graph_jobs g
           WHERE g.workspace_id = $3::uuid
             AND g.state = 'pending'
             {named_docs}
             AND (g.owner IS NULL
               OR g.owner = $2
               OR NOT EXISTS (SELECT 1 FROM repl_lease l
                              WHERE l.name = $1 AND l.holder = g.owner
                                AND l.lease_until > now()))
             AND EXISTS (SELECT 1 FROM lease)
           FOR UPDATE SKIP LOCKED
           LIMIT 1
         )
         UPDATE graph_jobs g
         SET owner = $2,
             claimed_at = now(),
             fence = (SELECT fence FROM lease),
             attempts = g.attempts + 1
         FROM picked
         WHERE g.workspace_id = picked.workspace_id
         RETURNING g.workspace_id::text AS workspace_id,
                   g.wiki_sha,
                   g.dirty_doc_ids,
                   COALESCE(g.fence, 0) AS fence,
                   g.attempts",
    ))
    .bind(lease_name(workspace_id))
    .bind(holder)
    .bind(workspace_id)
    .fetch_optional(pool)
    .await
    .context("claim graph_jobs")?;
    Ok(job.map(
        |(workspace_id, wiki_sha, dirty_doc_ids, fence, attempts)| GraphJob {
            workspace_id,
            wiki_sha,
            dirty_doc_ids,
            fence,
            attempts,
        },
    ))
}

/// No fixture documents: remember `wiki_sha` and finish the claim.
/// A newer flush that changed the sha leaves the row pending for the next claim.
pub async fn record_sha(pool: &PgPool, job: &GraphJob, holder: &str) -> anyhow::Result<String> {
    let deleted: Option<String> = sqlx::query_scalar(
        "DELETE FROM graph_jobs
         WHERE workspace_id = $1::uuid AND owner = $2 AND wiki_sha = $3
         RETURNING wiki_sha",
    )
    .bind(&job.workspace_id)
    .bind(holder)
    .bind(&job.wiki_sha)
    .fetch_optional(pool)
    .await
    .context("record graph_jobs sha")?;
    if deleted.is_none() {
        sqlx::query(
            "UPDATE graph_jobs
             SET owner = NULL, claimed_at = NULL, fence = NULL
             WHERE workspace_id = $1::uuid AND owner = $2",
        )
        .bind(&job.workspace_id)
        .bind(holder)
        .execute(pool)
        .await
        .context("release coalesced graph_jobs")?;
    }
    Ok(job.wiki_sha.clone())
}

/// Claim the pending row and run one `layout.write`. The job id is the entry
/// `tag`. The layout's fence is the writer lease. A holder who does not have
/// the lease is fenced and does not claim the row.
///
/// An empty `docs` records the sha and does not write. Markdown is not read.
pub async fn write_job(
    cluster: &Cluster,
    pool: &PgPool,
    workspace_id: &str,
    holder: &str,
    docs: &[Doc],
) -> anyhow::Result<i64> {
    let layout = open_writer(cluster, workspace_id, holder).await?;
    let Some(layout) = layout else {
        anyhow::bail!("fenced");
    };
    run_job(&layout, pool, workspace_id, holder, docs).await
}

/// Claim the pending row and run it on a layout this holder already has open.
///
/// A failure that will repeat (a key collision, an invalid doc id, a block
/// id outside its alphabet or repeated, an id `Body` refuses) marks the row
/// `failed` until the next flush. Any other failure, such as a graph write
/// that was not acked, releases the claim and leaves the row `pending`, with
/// `attempts` and `last_error` recorded, so the next claim retries it. Once
/// `attempts` reaches [`MAX_ATTEMPTS`] the row is `failed` with `last_error`
/// instead: a failure that keeps coming back is not retried every second
/// forever (review M6).
pub async fn run_job(
    layout: &Layout,
    pool: &PgPool,
    workspace_id: &str,
    holder: &str,
    docs: &[Doc],
) -> anyhow::Result<i64> {
    let Some(job) = claim_job(pool, workspace_id, holder).await? else {
        anyhow::bail!("no pending graph job");
    };
    if docs.is_empty() {
        record_sha(pool, &job, holder).await?;
        return Ok(0);
    }
    match project(layout, &job.workspace_id, docs).await {
        Ok(lsn) => {
            record_sha(pool, &job, holder).await?;
            Ok(lsn)
        }
        Err(err) if repeats(&err) => {
            mark_failed(pool, &job, holder, &format!("{err:#}")).await?;
            Err(err)
        }
        Err(err) if job.attempts >= MAX_ATTEMPTS => {
            mark_failed(
                pool,
                &job,
                holder,
                &format!("{err:#} (gave up after {} attempts)", job.attempts),
            )
            .await?;
            Err(err)
        }
        Err(err) => {
            release_pending(pool, &job, holder, &format!("{err:#}")).await?;
            Err(err)
        }
    }
}

/// The same docs would fail the same way on a retry. Known by the message:
/// `key collision`, and the errors `project` and `Body` return for a doc id,
/// a block id, and a record id (review M6).
fn repeats(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        let text = cause.to_string();
        text.contains("key collision")
            || text.contains("doc id must be")
            || text.contains("block id")
            || text.contains("record id")
    })
}

async fn release_pending(
    pool: &PgPool,
    job: &GraphJob,
    holder: &str,
    error: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE graph_jobs
         SET last_error = $3,
             owner = NULL,
             claimed_at = NULL,
             fence = NULL
         WHERE workspace_id = $1::uuid AND owner = $2",
    )
    .bind(&job.workspace_id)
    .bind(holder)
    .bind(error)
    .execute(pool)
    .await
    .context("graph_jobs release")?;
    Ok(())
}

async fn mark_failed(
    pool: &PgPool,
    job: &GraphJob,
    holder: &str,
    error: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE graph_jobs
         SET state = 'failed',
             last_error = $3,
             owner = NULL,
             claimed_at = NULL,
             fence = NULL
         WHERE workspace_id = $1::uuid AND owner = $2",
    )
    .bind(&job.workspace_id)
    .bind(holder)
    .bind(error)
    .execute(pool)
    .await
    .context("graph_jobs failed")?;
    Ok(())
}

#[cfg(test)]
mod repeat_tests {
    use super::repeats;
    use anyhow::anyhow;

    /// review M6: a failure that would repeat is known by its message, at any
    /// depth of the chain, and a write that was not acked, a copy's refusal,
    /// or a send that timed out are not among them.
    #[test]
    fn a_repeating_failure_is_known_by_its_message() {
        for text in [
            "key collision",
            "doc id must be letters and digits",
            "block id must be letters, digits, `_` or `-`, got \"h.2\"",
            "heading block id h2 repeats",
            "record id must be table:key, got heading:['doca', 'h.2']",
        ] {
            let err = anyhow!("project ws").context(anyhow!("{text}"));
            assert!(repeats(&err), "{text}");
        }
        for text in [
            "acked 0 of 1",
            "the copy rejected the body (fault)",
            "send to node 0 timed out",
        ] {
            let err = anyhow!("project ws").context(anyhow!("{text}"));
            assert!(!repeats(&err), "{text}");
        }
    }
}

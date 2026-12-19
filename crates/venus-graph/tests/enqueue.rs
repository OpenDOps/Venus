//! ss-cluster step-enqueue.
//! `cargo test -p venus-graph --test enqueue` with the sidecar and profile `graph`.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use sqlx::PgPool;
use surrealastic::{Cluster, Config, Owner};
// `apply` and `raw` are fault-only (scale-audit L9): `one_claim` uses both.
#[cfg(feature = "fault")]
use surrealastic::{apply, ApplyStatus, Body, Entry};
use venus_graph::{
    claim_job, commit_set_id, ensure_wiki, graph_database, lease_name, migrate_allocation,
    record_sha, run_job, set_node_url, write_job, Doc, GRAPH_JOBS_DDL, SURREAL_IMAGE,
};
use venus_sidecar::git::WikiConfig;
use venus_sidecar::pin::PinMap;
use venus_sidecar::queue::{flush_claimed, Claim};
use venus_sidecar::PAGE_DOC_UUID;

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[test]
fn sidecar_creates_the_same_graph_jobs_table() {
    let side = include_str!("../../venus-sidecar/src/queue.rs");
    assert!(
        side.contains(GRAPH_JOBS_DDL.trim()),
        "sidecar graph_jobs DDL must match venus-graph"
    );
    let hub = include_str!("../../venus-hub/src/schema.sql");
    assert!(
        !hub.contains("graph_jobs"),
        "hub schema must not create graph_jobs"
    );
}

/// One `graph_jobs` row carries that `wiki_sha`. `last_flushed` matches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn row_after_flush() {
    let _guard = LOCK.lock().await;
    let world = world();
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    let wiki = tempfile::tempdir().expect("wiki");
    let config = WikiConfig::new(wiki.path());

    let first = flush_wiki(&pool, &ws, &config).await;
    assert!(first.committed, "Row after flush");
    let sha = first.sha.expect("sha");
    assert_row(&pool, &ws, &sha).await;

    let second = flush_wiki(&pool, &ws, &config).await;
    let sha = second.sha.expect("sha");
    assert_row(&pool, &ws, &sha).await;
}

/// Stop graph and both search nodes. Flush still commits. `graph_jobs` still upserts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cluster_down() {
    let _guard = LOCK.lock().await;
    let world = world();
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    let wiki = tempfile::tempdir().expect("wiki");
    let config = WikiConfig::new(wiki.path());
    let _paused = pause_cluster(world);
    let outcome = flush_wiki(&pool, &ws, &config).await;
    assert!(outcome.committed, "Cluster down");
    let sha = outcome.sha.expect("sha");
    assert_row(&pool, &ws, &sha).await;
}

/// Two workers: one holds the writer lease. The other's writes are fenced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(feature = "fault")]
async fn one_claim() {
    let _guard = LOCK.lock().await;
    let world = world();
    unpause_board(world);
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    ensure_wiki(&world.pg, &ws, 2, 1).await.expect("wiki");
    let cluster = cluster(&world.pg).await;
    let layout = venus_graph::open_writer(&cluster, &ws, "worker-a")
        .await
        .expect("open")
        .expect("worker-a holds the lease");

    sqlx::query(
        "INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state)
         VALUES ($1::uuid, 'sha-flush', $2::text[], 'pending')",
    )
    .bind(&ws)
    .bind(vec![PAGE_DOC_UUID.to_string()])
    .execute(&pool)
    .await
    .expect("pending row");

    let (ours, theirs) = tokio::join!(
        claim_job(&pool, &ws, "worker-a"),
        claim_job(&pool, &ws, "worker-b"),
    );
    let job = ours.expect("claim").expect("One claim");
    assert!(theirs.expect("other claim").is_none(), "One claim");
    assert_eq!(job.wiki_sha, "sha-flush");
    assert!(job.fence > 0, "One claim");

    let holder: String =
        sqlx::query_scalar("SELECT holder FROM repl_lease WHERE name = $1 AND lease_until > now()")
            .bind(lease_name(&ws))
            .fetch_one(&pool)
            .await
            .expect("lease");
    assert_eq!(holder, "worker-a", "One claim");

    let lsn = venus_graph::project(&layout, &job.workspace_id, &[sample()])
        .await
        .expect("write");
    let logged = surrealastic::raw(
        &cluster,
        "0",
        &world.graph_url,
        "graph",
        &graph_database(&ws),
        &format!("SELECT tag FROM _repl_log:{lsn}"),
    )
    .await
    .expect("log");
    assert!(logged.contains(&ws), "One claim {logged}");

    let err = write_job(&cluster, &pool, &ws, "worker-b", &[sample()])
        .await
        .expect_err("fenced");
    assert!(err.to_string().contains("fenced"), "One claim: {err:#}");
    let reply = apply(
        &cluster,
        "0",
        &world.graph_url,
        "graph",
        &graph_database(&ws),
        &Entry {
            lsn: 1,
            prev: 0,
            prev_fence: 0,
            fence: 0,
            tag: "worker-b".into(),
            at: "2026-10-08T00:00:00Z".into(),
            body: Body::new(),
        },
    )
    .await
    .expect("other write");
    assert_eq!(reply.status, ApplyStatus::Fenced, "One claim");

    let recorded = record_sha(&pool, &job, "worker-a").await.expect("record");
    assert_eq!(recorded, "sha-flush", "One claim");
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM graph_jobs WHERE workspace_id = $1::uuid")
            .bind(&ws)
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(left, 0, "One claim");
    drop(layout);
}

/// A claimant that dies between the claim and its release leaves `owner` set on
/// the pending row (scale-audit M11, E7). The next holder of `writer:{ws}`
/// takes the row over, after a flush coalesced into it, whether or not the old
/// holder still holds some other lease. While the claimant's lease is valid,
/// its claim is untouched: another holder's claim is `None`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dead_claimant_row_is_reclaimed() {
    let _guard = LOCK.lock().await;
    let world = world();
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    ensure_wiki(&world.pg, &ws, 2, 1).await.expect("wiki");
    let lease = lease_name(&ws);
    sqlx::query(
        "INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state)
         VALUES ($1::uuid, 'sha-flush', $2::text[], 'pending')",
    )
    .bind(&ws)
    .bind(vec![PAGE_DOC_UUID.to_string()])
    .execute(&pool)
    .await
    .expect("pending row");

    // holder-a holds writer:{ws} and claims the row.
    set_lease(&pool, &lease, "holder-a", 3).await;
    let job = claim_job(&pool, &ws, "holder-a")
        .await
        .expect("claim a")
        .expect("holder-a claims the row");
    assert_eq!(job.wiki_sha, "sha-flush", "E7");
    assert_eq!(job.fence, 3, "E7: the claim carries the lease fence");
    assert_eq!(
        claimed(&pool, &ws).await,
        (Some("holder-a".into()), 1, Some(3)),
        "E7"
    );

    // holder-a's lease is valid: holder-b does not hold writer:{ws}, so it has
    // no claim, and the row stays holder-a's.
    assert!(
        claim_job(&pool, &ws, "holder-b")
            .await
            .expect("claim b")
            .is_none(),
        "E7: a live holder's claim is untouched"
    );
    assert_eq!(
        claimed(&pool, &ws).await,
        (Some("holder-a".into()), 1, Some(3)),
        "E7: a live holder's claim is untouched"
    );

    // holder-a dies. Its lease runs out; nobody holds writer:{ws}; no claim.
    sqlx::query("UPDATE repl_lease SET lease_until = now() - interval '1 second' WHERE name = $1")
        .bind(&lease)
        .execute(&pool)
        .await
        .expect("lease ran out");
    assert!(
        claim_job(&pool, &ws, "holder-b")
            .await
            .expect("claim b, nobody holds the lease")
            .is_none(),
        "E7: the claim needs the lease"
    );

    // holder-b takes writer:{ws}. holder-a may still hold another lease (a
    // second workspace the same process serves, or `monitor`): the row follows
    // writer:{ws}, not the holder's name. A flush coalesces into the pending
    // row and keeps its owner, as the sidecar does.
    set_lease(&pool, &lease, "holder-b", 4).await;
    sqlx::query(
        "INSERT INTO repl_lease (name, holder, fence, lease_until)
         VALUES ($1, 'holder-a', 1, now() + interval '1 minute')",
    )
    .bind(lease_name("other-wiki"))
    .execute(&pool)
    .await
    .expect("holder-a holds another lease");
    let wiki = tempfile::tempdir().expect("wiki");
    let flushed = flush_wiki(&pool, &ws, &WikiConfig::new(wiki.path())).await;
    assert!(flushed.committed, "E7: the flush commits");
    let sha = flushed.sha.expect("sha");
    assert_eq!(
        claimed(&pool, &ws).await,
        (Some("holder-a".into()), 1, Some(3)),
        "E7: a pending row keeps its owner across a flush"
    );

    let job = claim_job(&pool, &ws, "holder-b")
        .await
        .expect("claim b again")
        .expect("E7: the new holder reclaims the row of a dead claimant");
    assert_eq!(
        job.wiki_sha, sha,
        "E7: the coalesced sha is what is claimed"
    );
    assert_eq!(job.fence, 4, "E7: the reclaim carries holder-b's fence");
    assert_eq!(
        claimed(&pool, &ws).await,
        (Some("holder-b".into()), 2, Some(4)),
        "E7: the row is holder-b's now"
    );

    // holder-b finishes the job: the row it owns goes away.
    assert_eq!(
        record_sha(&pool, &job, "holder-b").await.expect("record"),
        sha
    );
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM graph_jobs WHERE workspace_id = $1::uuid")
            .bind(&ws)
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(left, 0, "E7");
}

/// What `claim_lease` writes for `holder` on lease `name`: a fence and a lease
/// that runs for a minute.
async fn set_lease(pool: &PgPool, name: &str, holder: &str, fence: i64) {
    sqlx::query(
        "UPDATE repl_lease
         SET holder = $2, fence = $3, lease_until = now() + interval '1 minute'
         WHERE name = $1",
    )
    .bind(name)
    .bind(holder)
    .bind(fence)
    .execute(pool)
    .await
    .expect("lease");
}

/// `owner`, `attempts`, `fence` of the wiki's `graph_jobs` row.
async fn claimed(pool: &PgPool, ws: &str) -> (Option<String>, i32, Option<i64>) {
    sqlx::query_as("SELECT owner, attempts, fence FROM graph_jobs WHERE workspace_id = $1::uuid")
        .bind(ws)
        .fetch_one(pool)
        .await
        .expect("graph_jobs row")
}

/// scale-audit M22 (D16): `serve`'s loop has no documents to project, so a
/// row whose `dirty_doc_ids` names docs — a re-queued tail's, or a flush's —
/// is not the loop's to finish: it stays `pending`, unclaimed, for a holder
/// that projects them (`run_job`, with documents), instead of being claimed
/// and deleted by `record_sha` with its docs unprojected. A row that names
/// no doc is claimed and recorded as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_serve_loop_leaves_a_row_that_names_docs() {
    let _guard = LOCK.lock().await;
    let world = world();
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    set_lease(&pool, &lease_name(&ws), "serve-loop", 5).await;
    // A re-queued row: no sha, the lost tail's docs.
    sqlx::query(
        "INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state)
         VALUES ($1::uuid, '', $2::text[], 'pending')",
    )
    .bind(&ws)
    .bind(vec!["doca".to_string(), "docb".to_string()])
    .execute(&pool)
    .await
    .expect("re-queued row");
    // What `serve`'s loop does with the wiki's row (main.rs).
    match venus_graph::claim_sha_job(&pool, &ws, "serve-loop").await {
        Ok(Some(job)) => match record_sha(&pool, &job, "serve-loop").await {
            Ok(sha) => eprintln!("graph_jobs {ws} {sha}"),
            Err(err) => eprintln!("graph_jobs record {ws}: {err:#}"),
        },
        Ok(None) => {}
        Err(err) => eprintln!("graph_jobs claim {ws}: {err:#}"),
    }
    let (state, owner, dirty): (String, Option<String>, Vec<String>) = sqlx::query_as(
        "SELECT state, owner, dirty_doc_ids FROM graph_jobs WHERE workspace_id = $1::uuid",
    )
    .bind(&ws)
    .fetch_one(&pool)
    .await
    .expect("the row that names docs survives the loop");
    assert_eq!(
        (state.as_str(), owner.as_deref()),
        ("pending", None),
        "the loop claimed the row that names docs"
    );
    assert_eq!(dirty, vec!["doca", "docb"], "the row lost its docs");
    // A holder with documents (`run_job`) still takes the row.
    let job = claim_job(&pool, &ws, "serve-loop")
        .await
        .expect("claim")
        .expect("a holder with documents takes the row");
    assert_eq!(job.dirty_doc_ids, vec!["doca", "docb"], "the claimed docs");
    sqlx::query(
        "UPDATE graph_jobs SET owner = NULL, claimed_at = NULL, fence = NULL
         WHERE workspace_id = $1::uuid",
    )
    .bind(&ws)
    .execute(&pool)
    .await
    .expect("release");
    // A row that names no doc is the loop's: claimed, and recorded.
    sqlx::query(
        "UPDATE graph_jobs SET wiki_sha = 'sha-flush', dirty_doc_ids = '{}'
         WHERE workspace_id = $1::uuid",
    )
    .bind(&ws)
    .execute(&pool)
    .await
    .expect("a row without docs");
    let job = venus_graph::claim_sha_job(&pool, &ws, "serve-loop")
        .await
        .expect("claim")
        .expect("a row without docs is claimed");
    assert_eq!(job.wiki_sha, "sha-flush", "the recorded sha");
    assert_eq!(
        record_sha(&pool, &job, "serve-loop").await.expect("record"),
        "sha-flush"
    );
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM graph_jobs WHERE workspace_id = $1::uuid")
            .bind(&ws)
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(left, 0, "a row without docs is recorded");
}

/// scale-audit M22 (D16): `lost` hands `requeue` the items of the discarded
/// tail beside the job tags, and the wiki's `graph_jobs` row merges them into
/// `dirty_doc_ids`, each doc once. A fresh row (the flush that ran the lost
/// job is recorded and gone) has no sha. A newer row keeps its sha and the
/// docs its flush named, and loses its claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_tail_requeues_its_docs() {
    let _guard = LOCK.lock().await;
    let world = world();
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let owner = venus_graph::GraphOwner::with_jobs(pool.clone());
    let set = format!("graph:{ws}");
    // No row is left: the flush that ran the lost job is recorded and gone.
    owner
        .lost(
            &set,
            &["job-lost".to_string()],
            &["docb".to_string(), "doca".to_string(), "docb".to_string()],
        )
        .await
        .expect("lost");
    assert_eq!(
        graph_job_row(&pool, &ws).await,
        (
            "".to_string(),
            "pending".to_string(),
            None,
            vec!["doca".to_string(), "docb".to_string()]
        ),
        "a fresh row names the lost docs, each once, and has no sha"
    );
    // A newer flush's row, claimed by its holder: the lost docs join the docs
    // that flush named, its sha stays, and the claim goes.
    sqlx::query("DELETE FROM graph_jobs WHERE workspace_id = $1::uuid")
        .bind(&ws)
        .execute(&pool)
        .await
        .expect("the first row is recorded");
    sqlx::query(
        "INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state)
         VALUES ($1::uuid, 'sha-new', ARRAY['docc']::text[], 'pending')",
    )
    .bind(&ws)
    .execute(&pool)
    .await
    .expect("the newer row");
    set_lease(&pool, &lease_name(&ws), "holder-new", 7).await;
    let job = claim_job(&pool, &ws, "holder-new")
        .await
        .expect("claim")
        .expect("the newer row is claimed");
    assert_eq!(job.wiki_sha, "sha-new", "the newer flush's sha");
    owner
        .lost(
            &set,
            &["job-lost-2".to_string()],
            &["doca".to_string(), "docc".to_string(), "docd".to_string()],
        )
        .await
        .expect("lost again");
    assert_eq!(
        graph_job_row(&pool, &ws).await,
        (
            "sha-new".to_string(),
            "pending".to_string(),
            None,
            vec!["doca".to_string(), "docc".to_string(), "docd".to_string()]
        ),
        "the lost docs join the newer flush's, each once; its sha stays; the claim goes"
    );
    assert_eq!(
        owner.lost_jobs(),
        vec!["job-lost".to_string(), "job-lost-2".to_string()],
        "the job tags are still recorded"
    );
}

/// `wiki_sha`, `state`, `owner`, and `dirty_doc_ids` (sorted) of the wiki's row.
async fn graph_job_row(pool: &PgPool, ws: &str) -> (String, String, Option<String>, Vec<String>) {
    let (sha, state, owner, mut dirty): (String, String, Option<String>, Vec<String>) = sqlx::query_as(
        "SELECT wiki_sha, state, owner, dirty_doc_ids FROM graph_jobs WHERE workspace_id = $1::uuid",
    )
    .bind(ws)
    .fetch_one(pool)
    .await
    .expect("graph_jobs row");
    dirty.sort();
    (sha, state, owner, dirty)
}

/// Review M6: a job that fails on a message `repeats` does not know (here
/// the commit copy rejects every body, through a fault) is released and
/// claimed again until `attempts` reaches 10. Then the row is `failed` with
/// `last_error` and `claim_job` no longer claims it. An operator's reset
/// makes it pending again with a fresh count, and the next claim runs it.
/// Before the fix the row was `pending` with `attempts` 10, and the next
/// claim took it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg(feature = "fault")]
async fn attempt_cap() {
    use surrealastic::Fault;

    let _guard = LOCK.lock().await;
    let world = world();
    unpause_board(world);
    ready(world).await;
    let pool = cluster_pool(&world.pg).await;
    let ws = workspace();
    ensure_wiki(&world.pg, &ws, 1, 1).await.expect("wiki");
    let cluster = cluster(&world.pg).await;
    let layout = venus_graph::open_writer(&cluster, &ws, "worker-cap")
        .await
        .expect("open")
        .expect("worker-cap holds the lease");
    let row = "SELECT state, owner, attempts, last_error FROM graph_jobs
               WHERE workspace_id = $1::uuid";
    /// A pending row with the count at zero: the sidecar's flush, or an
    /// operator's reset.
    async fn reset(pool: &PgPool, ws: &str) {
        sqlx::query(
            "INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state)
             VALUES ($1::uuid, 'sha-cap', ARRAY['doca']::text[], 'pending')
             ON CONFLICT (workspace_id) DO UPDATE
               SET wiki_sha = 'sha-cap', state = 'pending', owner = NULL,
                   claimed_at = NULL, fence = NULL, attempts = 0, last_error = NULL",
        )
        .bind(ws)
        .execute(pool)
        .await
        .expect("pending row");
    }
    reset(&pool, &ws).await;

    // Nine failures on an unknown message: each one releases the row.
    let set = commit_set_id(&ws);
    cluster.set_fault(&set, "0", Some(Fault::RejectBodyAlways));
    for attempt in 1..10 {
        let err = run_job(&layout, &pool, &ws, "worker-cap", &[sample()])
            .await
            .expect_err("Attempt cap: the faulted write fails");
        assert!(
            format!("{err:#}").contains("rejected the body"),
            "Attempt cap, attempt {attempt}: {err:#}"
        );
        let (state, owner, attempts, last_error): (String, Option<String>, i32, Option<String>) =
            sqlx::query_as(row)
                .bind(&ws)
                .fetch_one(&pool)
                .await
                .expect("row");
        assert_eq!(state, "pending", "Attempt cap, attempt {attempt}");
        assert!(
            owner.is_none(),
            "Attempt cap, attempt {attempt}: owner {owner:?}"
        );
        assert_eq!(
            attempts, attempt,
            "Attempt cap, attempt {attempt}: {attempts}"
        );
        assert!(
            last_error.is_some(),
            "Attempt cap, attempt {attempt}: last_error"
        );
    }

    // The tenth failure is past the cap: the row is failed, not released.
    let err = run_job(&layout, &pool, &ws, "worker-cap", &[sample()])
        .await
        .expect_err("Attempt cap: the tenth failure");
    assert!(
        format!("{err:#}").contains("rejected the body"),
        "Attempt cap: {err:#}"
    );
    let (state, owner, attempts, last_error): (String, Option<String>, i32, Option<String>) =
        sqlx::query_as(row)
            .bind(&ws)
            .fetch_one(&pool)
            .await
            .expect("row");
    assert_eq!(state, "failed", "Attempt cap: state");
    assert!(owner.is_none(), "Attempt cap: owner {owner:?} is still set");
    assert_eq!(attempts, 10, "Attempt cap: attempts");
    assert!(
        last_error
            .as_deref()
            .is_some_and(|text| text.contains("rejected the body")),
        "Attempt cap: last_error {last_error:?}"
    );
    let next = claim_job(&pool, &ws, "worker-cap")
        .await
        .expect("claim after the cap");
    assert!(next.is_none(), "Attempt cap: a failed row is claimed again");

    // An operator resets the row: pending again, the count starts over, and
    // the next claim runs it.
    cluster.set_fault(&set, "0", None);
    reset(&pool, &ws).await;
    let lsn = run_job(&layout, &pool, &ws, "worker-cap", &[sample()])
        .await
        .expect("Attempt cap: the reset job runs");
    assert!(lsn > 0, "Attempt cap: commit {lsn}");
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM graph_jobs WHERE workspace_id = $1::uuid")
            .bind(&ws)
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(left, 0, "Attempt cap: the reset job is recorded");
    drop(layout);
}

fn sample() -> Doc {
    Doc {
        doc_id: "doca".into(),
        git_path: "spec/doca.md".into(),
        title: "Title doca".into(),
        indexed_sha: "sha-1".into(),
        heading: "Overview".into(),
        body: "body of doca".into(),
        extra_headings: Vec::new(),
        mention: "11111111-1111-4111-8111-111111111111".into(),
        remove: false,
    }
}

async fn assert_row(pool: &PgPool, ws: &str, sha: &str) {
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM graph_jobs WHERE workspace_id = $1::uuid")
            .bind(ws)
            .fetch_one(pool)
            .await
            .expect("graph_jobs count");
    assert_eq!(rows, 1, "one graph_jobs row");
    let (wiki_sha, dirty): (String, Vec<String>) = sqlx::query_as(
        "SELECT wiki_sha, dirty_doc_ids FROM graph_jobs WHERE workspace_id = $1::uuid",
    )
    .bind(ws)
    .fetch_one(pool)
    .await
    .expect("graph_jobs row");
    assert_eq!(wiki_sha, sha, "wiki_sha");
    assert!(
        dirty.iter().any(|id| id == PAGE_DOC_UUID),
        "dirty doc ids {dirty:?}"
    );
    let flushed: Vec<String> =
        sqlx::query_scalar("SELECT git_sha FROM last_flushed WHERE workspace_id = $1::uuid")
            .bind(ws)
            .fetch_all(pool)
            .await
            .expect("last_flushed");
    assert!(!flushed.is_empty(), "last_flushed");
    assert!(
        flushed.iter().all(|git| git == sha),
        "last_flushed matches {flushed:?} {sha}"
    );
}

async fn flush_wiki(
    pool: &PgPool,
    ws: &str,
    wiki: &WikiConfig,
) -> venus_sidecar::queue::FlushOutcome {
    let bytes = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../venus-sidecar/tests/fixtures/seed-home.yjs"),
    )
    .expect("seed-home.yjs");
    venus_hub::db::push_update(pool, ws, PAGE_DOC_UUID, &bytes)
        .await
        .expect("pin");
    sqlx::query("DELETE FROM jobs WHERE workspace_id = $1::uuid")
        .bind(ws)
        .execute(pool)
        .await
        .expect("clear job");
    sqlx::query(
        "INSERT INTO jobs (workspace_id, reason, not_before)
         VALUES ($1::uuid, 'flush', now())",
    )
    .bind(ws)
    .execute(pool)
    .await
    .expect("jobs row");
    let mut tx = pool.begin().await.expect("lease begin");
    let owned: Option<String> = sqlx::query_scalar(
        "UPDATE jobs
         SET owner = 'flush-worker', lease_until = now() + interval '2 minutes'
         WHERE workspace_id = $1::uuid
         RETURNING workspace_id::text",
    )
    .bind(ws)
    .fetch_optional(&mut *tx)
    .await
    .expect("lease");
    tx.commit().await.expect("lease commit");
    assert_eq!(owned.as_deref(), Some(ws));
    let mut pins = PinMap::new();
    flush_claimed(
        pool,
        Claim {
            workspace_id: ws.to_string(),
            owner: "flush-worker".into(),
        },
        &mut pins,
        wiki,
        Duration::ZERO,
    )
    .await
    .expect("flush")
}

fn workspace() -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("{:08x}-1111-4111-a111-{:012x}", std::process::id(), n)
}

async fn ready(world: &World) {
    let pool = cluster_pool(&world.pg).await;
    venus_hub::db::migrate(&pool).await.expect("hub migrate");
    migrate_allocation(&world.pg).await.expect("allocation");
    set_node_url(&world.pg, "0", &world.graph_url)
        .await
        .expect("graph url");
}

fn config() -> Config {
    let mut config = Config::from_env();
    config.lease = Duration::from_secs(120);
    config.renew = Duration::from_secs(30);
    config.probe = Duration::from_millis(200);
    config.retain_log = false;
    config
}

async fn cluster(pg: &str) -> Cluster {
    Cluster::connect(pg, config()).await.expect("cluster")
}

async fn cluster_pool(pg: &str) -> PgPool {
    for _ in 0..40 {
        if let Ok(pool) = PgPool::connect(pg).await {
            if sqlx::query_scalar::<_, i32>("SELECT 1")
                .fetch_one(&pool)
                .await
                .is_ok()
            {
                return pool;
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    panic!("postgres pool {pg}");
}

struct World {
    pg: String,
    graph_url: String,
    graph_container: String,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        for name in [
            "venus-surreal-graph",
            "venus-surreal-search-0",
            "venus-surreal-search-1",
        ] {
            let listed = docker(&["ps", "-aq", "--filter", &format!("name={name}")]);
            for id in String::from_utf8_lossy(&listed.stdout).split_whitespace() {
                let _ = docker(&["unpause", id]);
                wait_healthy(id);
            }
        }
        graph_up(&["surreal-search-0", "surreal-search-1"]);
        for port in [28731_u16, 28732] {
            wait_port(port);
        }
        let (graph_url, graph_container) = ensure_graph();
        let name = format!("venus-enqueue-pg-{}", std::process::id());
        let _ = docker(&["rm", "-f", &name]);
        let started = docker(&[
            "run",
            "-d",
            "--name",
            &name,
            "-e",
            "POSTGRES_USER=venus",
            "-e",
            "POSTGRES_PASSWORD=venus",
            "-e",
            "POSTGRES_DB=venus",
            "-p",
            "127.0.0.1::5432",
            "postgres:16",
        ]);
        assert!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
        let mapped = docker(&["port", &name, "5432"]);
        let host_port = published_port(&mapped.stdout);
        wait_pg(&name);
        *PG_NAME.lock().unwrap_or_else(|err| err.into_inner()) = name;
        unsafe {
            atexit(remove_pg);
        }
        World {
            pg: format!("postgres://venus:venus@127.0.0.1:{host_port}/venus?sslmode=disable"),
            graph_url,
            graph_container,
        }
    })
}

fn ensure_graph() -> (String, String) {
    wait_healthy("venus-surreal-graph-1");
    let up = docker(&[
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "60",
        "surreal-graph",
    ]);
    if up.status.success() && surreal_on(28730) {
        return ("http://127.0.0.1:28730".into(), service_id("surreal-graph"));
    }
    let name = format!("venus-enqueue-graph-{}", std::process::id());
    let _ = docker(&["rm", "-f", &name]);
    let started = docker(&[
        "run",
        "-d",
        "--name",
        &name,
        "-p",
        "127.0.0.1::8000",
        "-e",
        "SURREAL_USER=venus",
        "-e",
        "SURREAL_PASS=venus",
        SURREAL_IMAGE,
        "start",
        "rocksdb:/tmp/graph.db",
    ]);
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let mapped = docker(&["port", &name, "8000"]);
    let host_port = published_port(&mapped.stdout);
    wait_port(host_port);
    (format!("http://127.0.0.1:{host_port}"), name)
}

fn surreal_on(port: u16) -> bool {
    let out = Command::new("curl")
        .args([
            "-sI",
            "--max-time",
            "2",
            &format!("http://127.0.0.1:{port}/health"),
        ])
        .output();
    let Ok(out) = out else { return false };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    text.contains("200") && !text.contains("nginx")
}

fn wait_port(port: u16) {
    for _ in 0..240 {
        if surreal_on(port) {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
    panic!(":{port} did not become healthy");
}

fn wait_pg(name: &str) {
    for _ in 0..60 {
        let ready = docker(&["exec", name, "pg_isready", "-U", "venus", "-d", "venus"]);
        if ready.status.success() {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
    panic!("postgres did not become ready");
}

struct Paused(Vec<String>);
impl Drop for Paused {
    fn drop(&mut self) {
        for id in &self.0 {
            let _ = docker(&["unpause", id]);
        }
    }
}

fn pause_cluster(world: &World) -> Paused {
    let mut ids = vec![world.graph_container.clone()];
    for service in ["surreal-search-0", "surreal-search-1"] {
        let id = service_id(service);
        assert!(!id.is_empty(), "missing {service}");
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in &ids {
        let _ = docker(&["unpause", id]);
        let out = docker(&["pause", id]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Paused(ids)
}

fn unpause_board(world: &World) {
    let _ = docker(&["unpause", &world.graph_container]);
    for service in ["surreal-search-0", "surreal-search-1", "surreal-graph"] {
        let id = service_id(service);
        if !id.is_empty() {
            let _ = docker(&["unpause", &id]);
        }
    }
}

/// `compose up --wait` fails at once on a container Docker still reports
/// `unhealthy` after an unpause, or whose name a removal from another test
/// binary still holds. Both clear within seconds.
fn graph_up(services: &[&str]) {
    let mut args = vec![
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        "300",
    ];
    args.extend_from_slice(services);
    for attempt in 1..=5 {
        for service in services {
            wait_healthy(&format!("venus-{service}-1"));
        }
        let out = docker(&args);
        if out.status.success() {
            return;
        }
        assert!(
            attempt < 5,
            "docker {}\n{}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        thread::sleep(Duration::from_secs(2));
    }
}

/// Docker reports a container `unhealthy` while paused and until its next probe
/// after unpause. `compose up --wait` fails on that instead of waiting.
fn wait_healthy(id: &str) {
    for _ in 0..60 {
        let out = docker(&[
            "inspect",
            "-f",
            "{{.State.Running}} {{if .State.Health}}{{.State.Health.Status}}{{end}}",
            id,
        ]);
        let text = String::from_utf8_lossy(&out.stdout);
        if text.trim() != "true unhealthy" {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn service_id(service: &str) -> String {
    let out = compose(&["ps", "-q", service]);
    out.lines().next().unwrap_or("").trim().to_string()
}

fn published_port(stdout: &[u8]) -> u16 {
    String::from_utf8_lossy(stdout)
        .lines()
        .find_map(|line| line.trim().rsplit(':').next()?.parse().ok())
        .unwrap_or_else(|| panic!("port map {}", String::from_utf8_lossy(stdout)))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker")
        .args(args)
        .current_dir(repo_root())
        .output()
        .unwrap_or_else(|err| panic!("docker {}: {err}", args.join(" ")))
}

fn compose(args: &[&str]) -> String {
    let mut full = vec!["compose"];
    full.extend_from_slice(args);
    let out = docker(&full);
    assert!(
        out.status.success(),
        "docker {}\n{}\n{}",
        full.join(" "),
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

static PG_NAME: Mutex<String> = Mutex::new(String::new());

unsafe extern "C" {
    fn atexit(cb: extern "C" fn()) -> i32;
}

extern "C" fn remove_pg() {
    let Ok(name) = PG_NAME.lock() else { return };
    if !name.is_empty() {
        let _ = Command::new("docker")
            .args(["rm", "-f", name.as_str()])
            .output();
    }
    let graph = format!("venus-enqueue-graph-{}", std::process::id());
    let _ = Command::new("docker")
        .args(["rm", "-f", graph.as_str()])
        .output();
}

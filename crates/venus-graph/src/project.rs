//! One layout write per job. The graph body and one search item per document.
//! The layout chooses the shard. This module does not.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use anyhow::Context;
use serde_json::json;
use surrealastic::{Body, BoxFut, Cluster, Config, Item, Layout, Monitor, Owner, Router, BASE_TAG, HOLE_TAG};

use crate::hkey::hkey;
use crate::schema::{graph_surql, search_surql};
use crate::{db_id, ensure_wiki, migrate_allocation, wiki_layout, DEV_REPLICA_COUNT};

/// A document in one job. `remove` deletes its graph rows and its search item.
/// The first heading is `heading` and `body`, stored as block id `h1`.
/// `extra_headings` are further headings of the same page.
#[derive(Debug, Clone)]
pub struct Doc {
    pub doc_id: String,
    pub git_path: String,
    pub title: String,
    pub indexed_sha: String,
    pub heading: String,
    pub body: String,
    pub extra_headings: Vec<HeadingBlock>,
    pub mention: String,
    pub remove: bool,
}

/// One heading besides the document's first. Its record id is
/// `heading:[docId, blockId]`.
#[derive(Debug, Clone)]
pub struct HeadingBlock {
    pub block_id: String,
    pub text: String,
    pub body: String,
}

/// Schema for the commit set and for each shard set. `rebuild` and `lost` run
/// only when the set is the commit set. Step 10 and step 13 call them.
///
/// `lost(set, tags, items)` (step 13): the tags are the job ids of a divergent
/// graph tail that was never acked, and the items the `doc_id`s its commits
/// named. The tags are recorded and handed to `rerun` when one is set (a
/// caller that re-runs fixture jobs), and with `jobs` the wiki's `graph_jobs`
/// row is put back to `pending` with the items merged into its
/// `dirty_doc_ids`, so the documents are projected again (scale-audit M22,
/// D16). The tags `hole` and `base` name no job and are skipped. A failed
/// re-queue is logged and does not fail `lost`: the rebuild that called it
/// goes on.
#[derive(Default)]
pub struct GraphOwner {
    lost: std::sync::Mutex<Vec<String>>,
    lost_items: std::sync::Mutex<Vec<String>>,
    rerun: Option<tokio::sync::mpsc::UnboundedSender<(String, Vec<String>)>>,
    jobs: Option<sqlx::PgPool>,
}

impl GraphOwner {
    /// `lost` sends each set's job tags here.
    pub fn with_rerun(rerun: tokio::sync::mpsc::UnboundedSender<(String, Vec<String>)>) -> Self {
        Self {
            rerun: Some(rerun),
            ..Self::default()
        }
    }

    /// `lost` re-queues the wiki's `graph_jobs` row.
    pub fn with_jobs(jobs: sqlx::PgPool) -> Self {
        Self {
            jobs: Some(jobs),
            ..Self::default()
        }
    }

    /// Every job tag `lost` received, in order.
    pub fn lost_jobs(&self) -> Vec<String> {
        self.lost.lock().unwrap_or_else(|err| err.into_inner()).clone()
    }

    /// Every item `lost` received beside the tags, in order (scale-audit M22).
    pub fn lost_items(&self) -> Vec<String> {
        self.lost_items
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

impl Owner for GraphOwner {
    fn schema<'a>(&'a self, set: &'a str) -> BoxFut<'a, anyhow::Result<Vec<String>>> {
        Box::pin(async move {
            if set.starts_with("graph:") {
                Ok(vec![graph_surql()])
            } else if set.starts_with("search:") {
                Ok(vec![search_surql()])
            } else {
                anyhow::bail!("schema for an unknown set");
            }
        })
    }

    fn rebuild<'a>(&'a self, set: &'a str) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if !set.starts_with("graph:") {
                anyhow::bail!("rebuild runs on the commit set");
            }
            Ok(())
        })
    }

    fn lost<'a>(
        &'a self,
        set: &'a str,
        tags: &'a [String],
        items: &'a [String],
    ) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let Some(ws) = set.strip_prefix("graph:") else {
                anyhow::bail!("lost runs on the commit set");
            };
            let jobs: Vec<String> = tags
                .iter()
                .filter(|tag| tag.as_str() != HOLE_TAG && tag.as_str() != BASE_TAG && !tag.is_empty())
                .cloned()
                .collect();
            if jobs.is_empty() && items.is_empty() {
                return Ok(());
            }
            eprintln!(
                "venus-graph: lost {set}: re-run {} job(s), {} item(s)",
                jobs.len(),
                items.len()
            );
            self.lost
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .extend(jobs.iter().cloned());
            self.lost_items
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .extend(items.iter().cloned());
            if let Some(rerun) = &self.rerun {
                if !jobs.is_empty() {
                    let _ = rerun.send((set.to_string(), jobs.clone()));
                }
            }
            if let Some(pool) = &self.jobs {
                if let Err(err) = requeue(pool, ws, items).await {
                    eprintln!("venus-graph: lost {set}: re-queue graph_jobs: {err:#}");
                }
            }
            Ok(())
        })
    }
}

/// Put the wiki's `graph_jobs` row back to `pending`, so the holder of
/// `writer:{ws}` projects its documents again: the items a discarded tail
/// named are merged into `dirty_doc_ids`, each once, beside the docs a newer
/// flush already named, and the row's `wiki_sha` is kept (scale-audit M22,
/// D16). A fresh row, when the flush that ran the lost job is gone, has no
/// sha; `serve`'s loop leaves a row that names docs to a holder that projects
/// them (`jobs::claim_sha_job`). A workspace id that is not a UUID has no row.
async fn requeue(pool: &sqlx::PgPool, ws: &str, items: &[String]) -> anyhow::Result<()> {
    if uuid_like(ws) {
        crate::jobs::ensure_graph_jobs(pool).await?;
        sqlx::query(
            "INSERT INTO graph_jobs (workspace_id, wiki_sha, dirty_doc_ids, state)
             VALUES (
               $1::uuid, '',
               (SELECT COALESCE(array_agg(DISTINCT id), ARRAY[]::text[]) FROM unnest($2::text[]) AS id),
               'pending'
             )
             ON CONFLICT (workspace_id) DO UPDATE
               SET state = 'pending', owner = NULL, claimed_at = NULL, fence = NULL,
                   dirty_doc_ids = (
                     SELECT COALESCE(array_agg(DISTINCT id), ARRAY[]::text[])
                     FROM unnest(graph_jobs.dirty_doc_ids || EXCLUDED.dirty_doc_ids) AS id
                   )",
        )
        .bind(ws)
        .bind(items)
        .execute(pool)
        .await
        .context("re-queue graph_jobs")?;
    }
    Ok(())
}

fn uuid_like(text: &str) -> bool {
    text.len() == 36
        && text
            .chars()
            .enumerate()
            .all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Claim `writer:{ws}` and apply schema through the hook. `None` when another
/// holder already has the lease: this call does not write.
pub async fn open_writer(
    cluster: &Cluster,
    ws: &str,
    holder: &str,
) -> anyhow::Result<Option<Layout>> {
    open_writer_with(cluster, ws, holder, Arc::new(GraphOwner::default())).await
}

/// `open_writer` with a chosen owner, for `lost` (step 13).
pub async fn open_writer_with(
    cluster: &Cluster,
    ws: &str,
    holder: &str,
    owner: Arc<GraphOwner>,
) -> anyhow::Result<Option<Layout>> {
    crate::allocation::validate_workspace_id(ws)?;
    match Layout::open(
        cluster.clone(),
        &db_id(ws),
        holder,
        Some(owner as Arc<dyn Owner>),
    )
    .await
    {
        Ok(layout) => Ok(Some(layout)),
        Err(err) if lease_held(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Lease holder name of this process, for `writer:{ws}` and `monitor`. A lease
/// claim by the same holder is a renewal, so two processes must never share
/// one. The name is the head, the host, the pid, and the start time in
/// nanoseconds: `VENUS_GRAPH_HOLDER` is the head when set, `venus-graph`
/// otherwise (scale-audit L9: a configured name alone is shared by every
/// process that sets it). In containers every process is often pid 1, and a
/// restarted container keeps its hostname (step 11 review, issue 2). The
/// start time is read once per process, so two calls here agree.
pub fn holder_name(configured: Option<&str>, host: Option<&str>) -> String {
    let head = configured
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("venus-graph");
    let host = host
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_else(|| "host".to_string());
    format!("{head}-{host}-{}-{:x}", std::process::id(), started_at())
}

/// This process's start nonce: nanoseconds since the epoch at the first call.
fn started_at() -> u128 {
    static STARTED: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *STARTED.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|at| at.as_nanos())
            .unwrap_or(0)
    })
}

/// Layouts this process holds, the router started with them, and the
/// monitor, which probes nodes while this process holds lease `monitor`.
/// The leases are given up by [`Served::shutdown`], not by a drop.
pub struct Served {
    pub layouts: Vec<Option<Layout>>,
    pub router: Router,
    pub monitor: Monitor,
    cluster: Cluster,
    jobs: sqlx::PgPool,
    workspaces: Vec<String>,
    holder: String,
    last_attempt: Vec<Option<std::time::Instant>>,
}

impl Served {
    /// Drop any layout whose writer stopped and attempt to re-claim unheld
    /// workspaces, at most once per `renew` interval per workspace (D10, C3).
    pub async fn reconcile_layouts(&mut self) {
        let backoff = self.cluster.config().renew;
        let mut opening = tokio::task::JoinSet::new();
        for (i, slot) in self.layouts.iter_mut().enumerate() {
            if slot.as_ref().is_some_and(Layout::is_stopped) {
                *slot = None;
                self.last_attempt[i] = Some(std::time::Instant::now());
            }
            if slot.is_some() {
                continue;
            }
            if self.last_attempt[i].is_some_and(|at| at.elapsed() < backoff) {
                continue;
            }
            self.last_attempt[i] = Some(std::time::Instant::now());
            let cluster = self.cluster.clone();
            let ws = self.workspaces[i].clone();
            let holder = self.holder.clone();
            let owner = Arc::new(GraphOwner::with_jobs(self.jobs.clone()));
            opening.spawn(async move {
                let res = open_writer_with(&cluster, &ws, &holder, owner).await;
                (i, ws, res)
            });
        }
        while let Some(joined) = opening.join_next().await {
            match joined {
                Ok((i, _ws, Ok(Some(layout)))) => self.layouts[i] = Some(layout),
                Ok((_, _ws, Ok(None))) => {}
                Ok((_, ws, Err(err))) => eprintln!("venus-graph serve: reclaim {ws}: {err:#}"),
                Err(err) => eprintln!("venus-graph serve: reclaim task: {err:#}"),
            }
        }
    }

    /// Stop, and give the leases up at once so a stand-by takes them on its
    /// next try instead of after `REPL_LEASE_MS` (scale-audit L3). Dropping
    /// the value keeps them: `Layout::drop` and `Monitor::drop` stop the
    /// tasks and leave `repl_lease` as a process that died does. The monitor
    /// gives `monitor` up through its fence. A `writer:{ws}` lease is expired
    /// for a layout this process still holds; a stopped one lost its lease
    /// already, and it may be another holder's now.
    pub async fn shutdown(mut self) {
        for (slot, ws) in self.layouts.iter_mut().zip(&self.workspaces) {
            let Some(layout) = slot.take() else {
                continue;
            };
            let held = !layout.is_stopped();
            drop(layout);
            if held {
                let lease = crate::lease_name(ws);
                if let Err(err) = self.cluster.expire_lease(&lease).await {
                    eprintln!("venus-graph serve: release {lease}: {err:#}");
                }
            }
        }
        self.monitor.shutdown().await;
    }
}

/// Migrate, then hold the layout for each workspace. A workspace with no row
/// yet is created with `shard_count = 1`. A held lease yields `None` and no write.
/// The router listens for map changes for the life of the returned value.
pub async fn serve(
    database_url: &str,
    workspaces: &[String],
    holder: &str,
    config: Config,
) -> anyhow::Result<Served> {
    // Refuse a bad id before anything is migrated or named (review M2).
    for ws in workspaces {
        crate::allocation::validate_workspace_id(ws)?;
    }
    migrate_allocation(database_url).await?;
    for ws in workspaces {
        if wiki_layout(database_url, ws).await.is_err() {
            ensure_wiki(
                database_url,
                ws,
                1,
                i32::try_from(DEV_REPLICA_COUNT).expect("replica_count"),
            )
            .await?;
        }
    }
    let cluster = Cluster::connect(database_url, config)
        .await
        .context("serve cluster")?;
    let jobs = sqlx::PgPool::connect(database_url)
        .await
        .context("graph_jobs postgres")?;
    // The table the claim loop reads, once here: not on every claim (review M6).
    crate::jobs::ensure_graph_jobs(&jobs).await?;
    // Start the monitor and router before opening workspaces so reads and
    // health probes are live even if one workspace is waiting on quorum (D11, H9).
    let monitor = Monitor::start(cluster.clone(), holder)
        .await
        .context("monitor")?;
    let router = Router::start(cluster.clone())
        .await
        .context("search router")?;
    let mut opening = tokio::task::JoinSet::new();
    for (i, ws) in workspaces.iter().enumerate() {
        let cluster = cluster.clone();
        let ws = ws.clone();
        let holder = holder.to_string();
        let owner = Arc::new(GraphOwner::with_jobs(jobs.clone()));
        opening.spawn(async move {
            let layout = open_writer_with(&cluster, &ws, &holder, owner).await?;
            Ok::<_, anyhow::Error>((i, layout))
        });
    }
    let mut held: Vec<Option<Layout>> = std::iter::repeat_with(|| None)
        .take(workspaces.len())
        .collect();
    let mut last_attempt: Vec<Option<std::time::Instant>> = vec![None; workspaces.len()];
    while let Some(joined) = opening.join_next().await {
        let (i, layout) = joined.context("open workspace task")??;
        if layout.is_none() {
            last_attempt[i] = Some(std::time::Instant::now());
        }
        held[i] = layout;
    }
    Ok(Served {
        layouts: held,
        router,
        monitor,
        cluster,
        jobs,
        workspaces: workspaces.to_vec(),
        holder: holder.to_string(),
        last_attempt,
    })
}

/// Returns an `index_error` message when a document's search item exceeds the
/// per-item byte cap (`REPL_ENTRY_BYTES / 4`), or `None` when it fits (review H2).
pub(crate) fn item_size_error(search: &Body, max_bytes: u32) -> Option<String> {
    let size = Layout::item_byte_len(search);
    if size > max_bytes {
        Some(format!(
            "item too large: {size} bytes exceeds per-item cap of {max_bytes} bytes"
        ))
    } else {
        None
    }
}

/// Replace each document's graph rows and record one search item. One call,
/// one graph commit. The returned lsn is that commit. A removed document is a
/// delete item. `search_sha` and `search_error` are left unset.
/// A document whose search item exceeds the per-item byte cap is marked with
/// `index_error` on its `page` row and skipped from search so the rest of the
/// job still projects (review H2).
pub async fn project(layout: &Layout, job_id: &str, docs: &[Doc]) -> anyhow::Result<i64> {
    let mut body = Body::new();
    let mut items = Vec::with_capacity(docs.len());
    let item_cap = layout.max_item_bytes();
    for doc in docs {
        check_doc_id(&doc.doc_id)?;
        let key = hkey(&doc.doc_id);
        let page = page_id(&doc.doc_id);
        let headings = heading_blocks(doc)?;
        let mention = mention_id(&doc.doc_id, "h1", "uuid", 0);
        let mentions = plain_id("mentions", &doc.doc_id, "h1");
        // Every heading the page had, with its mentions and edges, found by
        // traversal from the page record. A heading this version dropped goes too.
        let heads = format!("array::flatten(SELECT VALUE ->contains->heading FROM {page})");
        body = body
            .statement(&format!(
                "DELETE array::flatten(SELECT VALUE ->mentions->mention FROM {heads})"
            ))?
            .statement(&format!(
                "DELETE array::flatten(SELECT VALUE ->mentions FROM {heads})"
            ))?
            .statement(&format!("DELETE {heads}"))?
            .statement(&format!(
                "DELETE array::flatten(SELECT VALUE ->contains FROM {page})"
            ))?;
        body = body
            .try_delete(&mentions)?
            .try_delete(&mention)?
            .try_delete(&page)?;
        for block in &headings {
            body = body.try_delete(&block.contains)?.try_delete(&block.id)?;
        }
        let mut rids = vec![page.clone()];
        rids.extend(headings.iter().map(|block| block.id.clone()));
        rids.push(mention.clone());
        if doc.remove {
            body = body.boundary();
            items.push(Item {
                key,
                item: doc.doc_id.clone(),
                tag: job_id.to_string(),
                rids,
                body: Body::new(),
                delete: true,
            });
            continue;
        }
        let mut search = Body::new().try_delete(&page)?.try_delete(&mention)?;
        for block in &headings {
            search = search.try_delete(&block.id)?;
        }
        search = search.try_upsert(
            &page,
            json!({
                "git_path": doc.git_path,
                "title": doc.title,
                "indexed_sha": doc.indexed_sha,
            }),
        )?;
        for block in &headings {
            search = search.try_upsert(
                &block.id,
                json!({
                    "doc_id": doc.doc_id,
                    "block_id": block.block_id,
                    "level": 1,
                    "text": block.text,
                    "body": block.body,
                    "indexed_sha": doc.indexed_sha,
                }),
            )?;
        }
        search = search.try_upsert(
            &mention,
            json!({
                "doc_id": doc.doc_id,
                "block_id": "h1",
                "kind": "uuid",
                "text": doc.mention,
                "norm": doc.mention,
                "indexed_sha": doc.indexed_sha,
            }),
        )?;
        if let Some(index_error) = item_size_error(&search, item_cap) {
            body = body
                .try_upsert(
                    &page,
                    json!({
                        "git_path": doc.git_path,
                        "title": doc.title,
                        "indexed_sha": doc.indexed_sha,
                        "hkey": key,
                        "pass": 1,
                        "index_error": index_error,
                        "incremental_count": 0,
                    }),
                )?
                .boundary();
            items.push(Item {
                key,
                item: doc.doc_id.clone(),
                tag: job_id.to_string(),
                rids,
                body: Body::new(),
                delete: true,
            });
            continue;
        }
        body = body.try_upsert(
            &page,
            json!({
                "git_path": doc.git_path,
                "title": doc.title,
                "indexed_sha": doc.indexed_sha,
                "hkey": key,
                "pass": 1,
                "incremental_count": 0,
            }),
        )?;
        for block in &headings {
            body = body
                .try_upsert(
                    &block.id,
                    json!({
                        "doc_id": doc.doc_id,
                        "block_id": block.block_id,
                        "level": 1,
                        "text": block.text,
                        "body": block.body,
                        "body_hash": body_hash(&block.body),
                        "indexed_sha": doc.indexed_sha,
                    }),
                )?
                .try_insert_relation(
                    &block.contains,
                    &page,
                    &block.id,
                    json!({
                        "source": "outline",
                        "from_doc": doc.doc_id,
                        "indexed_sha": doc.indexed_sha,
                    }),
                )?;
        }
        let primary = headings
            .iter()
            .find(|block| block.block_id == "h1")
            .expect("h1");
        body = body
            .try_upsert(
                &mention,
                json!({
                    "doc_id": doc.doc_id,
                    "block_id": "h1",
                    "kind": "uuid",
                    "text": doc.mention,
                    "norm": doc.mention,
                    "start": 0,
                    "end": doc.mention.len() as i64,
                    "pass": 1,
                    "indexed_sha": doc.indexed_sha,
                }),
            )?
            .try_insert_relation(
                &mentions,
                &primary.id,
                &mention,
                json!({
                    "source": "extract",
                    "from_doc": doc.doc_id,
                    "indexed_sha": doc.indexed_sha,
                }),
            )?
            .boundary();
        items.push(Item {
            key,
            item: doc.doc_id.clone(),
            tag: job_id.to_string(),
            rids,
            body: search,
            delete: false,
        });
    }
    layout
        .write(body, items)
        .await
        .with_context(|| format!("project {job_id}"))
}

struct WrittenHeading {
    block_id: String,
    text: String,
    body: String,
    id: String,
    contains: String,
}

/// The most bytes of a `doc_id`. It is part of every record id of its page and
/// of its item key.
const MAX_DOC_ID: usize = 256;

/// A document id is letters and digits, at most [`MAX_DOC_ID`] bytes. The length
/// is checked first, so an id of any size is refused before it is scanned. `jobs`
/// reads `doc id must be` to fail the row instead of re-queuing it.
fn check_doc_id(doc_id: &str) -> anyhow::Result<()> {
    if doc_id.len() > MAX_DOC_ID {
        anyhow::bail!("doc id must be at most {MAX_DOC_ID} bytes");
    }
    if doc_id.is_empty() || !doc_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        anyhow::bail!("doc id must be letters and digits");
    }
    Ok(())
}

/// The document's headings, `h1` first. Every block id is validated the way
/// `project` validates the doc id: a block id outside the alphabet
/// (`Body::is_id_part`: letters, digits, `_`, `-`) and a repeated one fail
/// the job, so no later builder sees an id it cannot write (review M6).
fn heading_blocks(doc: &Doc) -> anyhow::Result<Vec<WrittenHeading>> {
    let mut blocks = vec![WrittenHeading {
        block_id: "h1".to_string(),
        text: doc.heading.clone(),
        body: doc.body.clone(),
        id: heading_id(&doc.doc_id, "h1"),
        contains: contains_id(&doc.doc_id, "h1"),
    }];
    for extra in &doc.extra_headings {
        if !Body::is_id_part(&extra.block_id) {
            anyhow::bail!(
                "block id must be letters, digits, `_` or `-`, got {:?}",
                extra.block_id
            );
        }
        if !blocks.iter().any(|block| block.block_id == extra.block_id) {
            blocks.push(WrittenHeading {
                id: heading_id(&doc.doc_id, &extra.block_id),
                contains: contains_id(&doc.doc_id, &extra.block_id),
                block_id: extra.block_id.clone(),
                text: extra.text.clone(),
                body: extra.body.clone(),
            });
            continue;
        }
        anyhow::bail!("heading block id {} repeats", extra.block_id);
    }
    Ok(blocks)
}

fn page_id(doc_id: &str) -> String {
    format!("page:{doc_id}")
}

fn heading_id(doc_id: &str, block_id: &str) -> String {
    format!("heading:[{}, {}]", quoted(doc_id), quoted(block_id))
}

/// The edge from a page to one of its headings, keyed by the heading's pair.
/// A block id may hold a `-`, which a bare key cannot, so this is an array
/// key like the heading's.
fn contains_id(doc_id: &str, block_id: &str) -> String {
    format!("contains:[{}, {}]", quoted(doc_id), quoted(block_id))
}

fn mention_id(doc_id: &str, block_id: &str, kind: &str, start: i64) -> String {
    format!(
        "mention:[{}, {}, {}, {start}]",
        quoted(doc_id),
        quoted(block_id),
        quoted(kind)
    )
}

/// `{table}:{docId}{suffix}` with a suffix that is letters and digits. The
/// `mentions` edge of a page's `h1`.
fn plain_id(table: &str, doc_id: &str, suffix: &str) -> String {
    format!("{table}:{doc_id}{suffix}")
}

/// One part of an array key, quoted. The parts are validated before they get
/// here (the doc id in `project`, each block id in `heading_blocks`), and
/// `Body` refuses an id with a part outside `Body::is_id_part`, so a part
/// that slipped through fails the write instead of panicking (review M6).
fn quoted(part: &str) -> String {
    format!("'{part}'")
}

fn body_hash(body: &str) -> String {
    use sha2::{Digest, Sha256};
    hex_encode(&Sha256::digest(body.as_bytes()))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

fn lease_held(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.to_string().contains("lease is held"))
}

#[cfg(test)]
mod holder_tests {
    use super::holder_name;

    /// The configured name is the head of the holder name, trimmed.
    #[test]
    fn configured_name_wins() {
        let name = holder_name(Some(" serve-a "), Some("box"));
        assert!(name.starts_with("serve-a-box-"), "{name}");
        assert_ne!(holder_name(Some(""), Some("box")), "");
    }

    /// Two containers with pid 1 and the same image still get two names:
    /// the host differs, and so does the start time.
    #[test]
    fn same_pid_other_host() {
        let a = holder_name(None, Some("node-a"));
        let b = holder_name(None, Some("node-b"));
        assert!(a.starts_with("venus-graph-node-a-"), "{a}");
        assert!(b.starts_with("venus-graph-node-b-"), "{b}");
        assert!(a.contains(&format!("-{}-", std::process::id())), "{a}");
        assert_ne!(a, b);
    }

    /// scale-audit L9: a configured name is the head of a per-process name,
    /// not the whole of it: `claim_lease` takes the same holder as a renewal,
    /// so two processes with one `VENUS_GRAPH_HOLDER` would both be the
    /// writer. The tail is the unconfigured branch's (host, pid, start nonce),
    /// and two calls from one process agree: a process renews its own lease.
    #[test]
    fn configured_name_is_per_process() {
        let a = holder_name(Some("ops"), Some("box"));
        assert_eq!(
            a,
            holder_name(Some("ops"), Some("box")),
            "one process, one name"
        );
        let bare = holder_name(None, Some("box"));
        let tail = bare.strip_prefix("venus-graph").expect("the default head");
        assert_eq!(
            a,
            format!("ops{tail}"),
            "the configured name carries the per-process tail"
        );
    }

    /// The child side of `two_processes_one_configured_name`: prints this
    /// process's name. Ignored: the parent runs it in a process of its own.
    #[test]
    #[ignore]
    fn holder_child() {
        println!("HOLDER={}", holder_name(Some("ops"), Some("box")));
    }

    /// scale-audit L9: two processes with one configured name get two names.
    /// The second process is this test binary run again (`holder_child`).
    #[test]
    fn two_processes_one_configured_name() {
        let mine = holder_name(Some("ops"), Some("box"));
        let exe = std::env::current_exe().expect("current test binary");
        let output = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "project::holder_tests::holder_child",
                "--nocapture",
            ])
            .output()
            .expect("spawn holder_child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let theirs = stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("HOLDER="))
            .unwrap_or_else(|| panic!("the child did not print its name: {stdout}"));
        assert_ne!(mine, theirs, "two processes, one name: {mine}");
    }
}

#[cfg(test)]
mod heading_tests {
    use super::{heading_blocks, Doc, HeadingBlock};

    fn doc(extras: &[&str]) -> Doc {
        Doc {
            doc_id: "doca".to_string(),
            git_path: "docs/doca.md".to_string(),
            title: "Title doca".to_string(),
            indexed_sha: "sha".to_string(),
            heading: "Overview".to_string(),
            body: "body".to_string(),
            extra_headings: extras
                .iter()
                .map(|block_id| HeadingBlock {
                    block_id: block_id.to_string(),
                    text: "Heading".to_string(),
                    body: "text".to_string(),
                })
                .collect(),
            mention: "11111111-1111-4111-8111-111111111111".to_string(),
            remove: false,
        }
    }

    /// review M6: a block id with a `-` is kept, and its heading and edge are
    /// array keys. A block id outside the alphabet fails the job with an
    /// error that names it, and so does a repeated one, `h1` included.
    #[test]
    fn block_ids_follow_the_alphabet() {
        let blocks = heading_blocks(&doc(&["h-2"])).expect("a block id with a dash");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].block_id, "h-2");
        assert_eq!(blocks[1].id, "heading:['doca', 'h-2']");
        assert_eq!(blocks[1].contains, "contains:['doca', 'h-2']");
        for bad in ["h.2", "h 2", "", "h/2", "h'2"] {
            let err = heading_blocks(&doc(&[bad])).err().expect(bad);
            assert!(
                format!("{err:#}").contains("block id must be"),
                "{bad:?}: {err:#}"
            );
        }
        for extras in [&["h2", "h2"][..], &["h1"][..]] {
            let err = heading_blocks(&doc(extras))
                .err()
                .expect("a repeated block id");
            assert!(
                format!("{err:#}").contains("heading block id h1 repeats")
                    || format!("{err:#}").contains("heading block id h2 repeats"),
                "{extras:?}: {err:#}"
            );
        }
    }
}

#[cfg(test)]
mod doc_id_tests {
    use super::{check_doc_id, MAX_DOC_ID};

    /// review M17: an id of any length was accepted and became part of every
    /// record id and of the item key. At the cap it is kept; one byte more is
    /// refused with the phrase `jobs` fails a row on.
    #[test]
    fn oversized_item_returns_index_error() {
        let small = surrealastic::Body::new()
            .statement("UPSERT page:a SET title = 'ok';")
            .unwrap();
        let len = surrealastic::Layout::item_byte_len(&small);
        assert!(super::item_size_error(&small, len).is_none());
        let err = super::item_size_error(&small, len.saturating_sub(1))
            .expect("body over cap must return index_error");
        assert!(err.contains("item too large"), "got: {err}");
    }

    #[test]
    fn doc_id_is_capped() {
        assert!(check_doc_id(&"a".repeat(MAX_DOC_ID)).is_ok());
        let err = check_doc_id(&"a".repeat(257)).expect_err("a 257-byte id");
        assert!(
            format!("{err:#}").contains("doc id must be at most 256 bytes"),
            "{err:#}"
        );
        for bad in ["", "a-b", "a_b"] {
            let err = check_doc_id(bad).expect_err(bad);
            assert!(
                format!("{err:#}").contains("doc id must be"),
                "{bad:?}: {err:#}"
            );
        }
    }
}

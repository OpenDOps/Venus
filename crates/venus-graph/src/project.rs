//! One layout write per job. The graph body and one search item per document.
//! The layout chooses the shard. This module does not.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use anyhow::Context;
use serde_json::json;
use surrealastic::{Body, BoxFut, Cluster, Config, Item, Layout, Owner, Router};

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
pub struct GraphOwner;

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

    fn lost<'a>(&'a self, set: &'a str, _tags: &'a [String]) -> BoxFut<'a, anyhow::Result<()>> {
        Box::pin(async move {
            if !set.starts_with("graph:") {
                anyhow::bail!("lost runs on the commit set");
            }
            Ok(())
        })
    }
}

/// Claim `writer:{ws}` and apply schema through the hook. `None` when another
/// holder already has the lease: this call does not write.
pub async fn open_writer(
    cluster: &Cluster,
    ws: &str,
    holder: &str,
) -> anyhow::Result<Option<Layout>> {
    match Layout::open(
        cluster.clone(),
        &db_id(ws),
        holder,
        Some(Arc::new(GraphOwner)),
    )
    .await
    {
        Ok(layout) => Ok(Some(layout)),
        Err(err) if lease_held(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Layouts this process holds, and the router started with them.
pub struct Served {
    pub layouts: Vec<Option<Layout>>,
    pub router: Router,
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
    let mut held = Vec::new();
    for ws in workspaces {
        held.push(open_writer(&cluster, ws, holder).await?);
    }
    let router = Router::start(cluster).await.context("search router")?;
    Ok(Served {
        layouts: held,
        router,
    })
}

/// Replace each document's graph rows and record one search item. One call,
/// one graph commit. The returned lsn is that commit. A removed document is a
/// delete item. `search_sha` and `search_error` are left unset.
pub async fn project(layout: &Layout, job_id: &str, docs: &[Doc]) -> anyhow::Result<i64> {
    let mut body = Body::new();
    let mut items = Vec::with_capacity(docs.len());
    for doc in docs {
        if doc.doc_id.is_empty() || !doc.doc_id.chars().all(|c| c.is_ascii_alphanumeric()) {
            anyhow::bail!("doc id must be letters and digits");
        }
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
        body = body.delete(&mentions).delete(&mention).delete(&page);
        for block in &headings {
            body = body.delete(&block.contains).delete(&block.id);
        }
        let mut rids = vec![page.clone()];
        rids.extend(headings.iter().map(|block| block.id.clone()));
        rids.push(mention.clone());
        if doc.remove {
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
        body = body.upsert(
            &page,
            json!({
                "git_path": doc.git_path,
                "title": doc.title,
                "indexed_sha": doc.indexed_sha,
                "hkey": key,
                "pass": 1,
                "incremental_count": 0,
            }),
        );
        for block in &headings {
            body = body
                .upsert(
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
                )
                .insert_relation(
                    &block.contains,
                    &page,
                    &block.id,
                    json!({
                        "source": "outline",
                        "from_doc": doc.doc_id,
                        "indexed_sha": doc.indexed_sha,
                    }),
                );
        }
        let primary = headings
            .iter()
            .find(|block| block.block_id == "h1")
            .expect("h1");
        body = body
            .upsert(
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
            )
            .insert_relation(
                &mentions,
                &primary.id,
                &mention,
                json!({
                    "source": "extract",
                    "from_doc": doc.doc_id,
                    "indexed_sha": doc.indexed_sha,
                }),
            );
        let mut search = Body::new().delete(&page).delete(&mention);
        for block in &headings {
            search = search.delete(&block.id);
        }
        search = search.upsert(
            &page,
            json!({
                "git_path": doc.git_path,
                "title": doc.title,
                "indexed_sha": doc.indexed_sha,
            }),
        );
        for block in &headings {
            search = search.upsert(
                &block.id,
                json!({
                    "doc_id": doc.doc_id,
                    "block_id": block.block_id,
                    "level": 1,
                    "text": block.text,
                    "body": block.body,
                    "indexed_sha": doc.indexed_sha,
                }),
            );
        }
        search = search.upsert(
            &mention,
            json!({
                "doc_id": doc.doc_id,
                "block_id": "h1",
                "kind": "uuid",
                "text": doc.mention,
                "norm": doc.mention,
                "indexed_sha": doc.indexed_sha,
            }),
        );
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

fn heading_blocks(doc: &Doc) -> anyhow::Result<Vec<WrittenHeading>> {
    let mut blocks = vec![WrittenHeading {
        block_id: "h1".to_string(),
        text: doc.heading.clone(),
        body: doc.body.clone(),
        id: heading_id(&doc.doc_id, "h1"),
        contains: plain_id("contains", &doc.doc_id, "h1"),
    }];
    for extra in &doc.extra_headings {
        if !blocks.iter().any(|block| block.block_id == extra.block_id) {
            blocks.push(WrittenHeading {
                id: heading_id(&doc.doc_id, &extra.block_id),
                contains: plain_id("contains", &doc.doc_id, &extra.block_id),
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

fn mention_id(doc_id: &str, block_id: &str, kind: &str, start: i64) -> String {
    format!(
        "mention:[{}, {}, {}, {start}]",
        quoted(doc_id),
        quoted(block_id),
        quoted(kind)
    )
}

fn plain_id(table: &str, doc_id: &str, suffix: &str) -> String {
    format!("{table}:{doc_id}{}", quoted_bare(suffix))
}

fn quoted(part: &str) -> String {
    format!("'{}'", quoted_bare(part))
}

fn quoted_bare(part: &str) -> String {
    assert!(
        !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "record id part {part}"
    );
    part.to_string()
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

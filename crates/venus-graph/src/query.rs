//! Word search and exact lookup. The layout names the shard. This module does not.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context;
use serde_json::Value;
use surrealastic::{PartialShard, Router};

use crate::hkey::hkey;
use crate::{commit_set_id, db_id};

/// One merged hit. `unverified` means the graph did not answer, so the fields
/// came from the search row.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub doc_id: String,
    pub title: String,
    pub git_path: String,
    pub text: String,
    pub block_id: String,
    pub level: i64,
    pub score: f64,
    pub unverified: bool,
}

/// A word search. `lagging` is `Some(true)` when a shard cursor this process applied
/// is behind its commit head, and `None` when the caller passed no layout (a
/// router that does not hold the writer lease cannot know).
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOut {
    pub hits: Vec<Hit>,
    pub partial: Vec<PartialShard>,
    pub lagging: Option<bool>,
}

/// An exact `mention.norm` match. Read from the graph set only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactHit {
    pub doc_id: String,
    pub norm: String,
}

/// The most hits one `search` returns. A caller that needs more pages with `offset`.
const MAX_K: u32 = 100;
/// The most hits one `search` skips: the deepest first page.
const MAX_OFFSET: u32 = 1_000;
/// The most bytes of `words`, or of the `norm` of an `exact` lookup. The text is a
/// term for the analyzer on every shard, so it is refused before it is scanned.
const MAX_TEXT: usize = 512;

/// `@@` across the wiki, or across the one shard that holds `doc_id`.
pub async fn search(
    router: &Router,
    layout: Option<&surrealastic::Layout>,
    ws: &str,
    words: &str,
    k: u32,
    offset: u32,
    doc_id: Option<&str>,
    min_commit: Option<i64>,
    min_lsn: Option<i64>,
) -> anyhow::Result<SearchOut> {
    let timeout = router.shard_timeout();
    let query = search_sql(words, k, offset)?;
    let key = doc_id.map(hkey);
    let read = router
        .read_layout(&db_id(ws), &query, min_commit, key, timeout)
        .await
        .context("search read")?;
    let found = page(merge_hits(parse_hits(&read.rows)), k, offset);
    let hits = match hydrate(router, ws, &found, min_lsn, router.hydrate_budget()).await {
        Ok(rows) => keep_or_drop(found, rows),
        Err(_) => found
            .into_iter()
            .map(|mut hit| {
                hit.unverified = true;
                hit
            })
            .collect(),
    };
    let lagging = match layout {
        Some(layout) => Some(layout.cached_lag().await.iter().any(|row| row.behind > 0)),
        None => None,
    };
    Ok(SearchOut {
        hits,
        partial: read.partial,
        lagging,
    })
}

/// `norm` on the graph. Search nodes are not dialed.
pub async fn exact(
    router: &Router,
    ws: &str,
    norm: &str,
    min_lsn: Option<i64>,
) -> anyhow::Result<Vec<ExactHit>> {
    let query = format!(
        "SELECT doc_id, norm FROM mention WHERE norm = '{}' LIMIT 20",
        literal(norm)?
    );
    let reply = router
        .read_set(
            &commit_set_id(ws),
            &query,
            None,
            min_lsn,
            Duration::from_secs(2),
        )
        .await
        .map_err(|err| anyhow::anyhow!(err))
        .context("exact read")?;
    Ok(parse_exact(reply))
}

/// `heading_text` indexes `text` and `body`. Surreal matches both through
/// `text @1@`. A `body @1@` predicate is rejected once a later record is indexed.
/// The `LIMIT` is `k + offset`: the page, and every hit it hydrates. Each of the
/// two is capped, since nothing else bounds the read a caller can ask for.
fn search_sql(words: &str, k: u32, offset: u32) -> anyhow::Result<String> {
    if k > MAX_K {
        anyhow::bail!("k must be at most {MAX_K}");
    }
    if offset > MAX_OFFSET {
        anyhow::bail!("offset must be at most {MAX_OFFSET}");
    }
    let words = literal(words)?;
    let limit = k.saturating_add(offset).max(1);
    Ok(format!(
        "SELECT type::string(id) AS rid, doc_id, text, block_id, level, search::score(1) AS score, \
         type::thing('page', doc_id).title AS title, \
         type::thing('page', doc_id).git_path AS git_path \
         FROM heading WHERE text @1@ '{words}' \
         ORDER BY score DESC LIMIT {limit}"
    ))
}

/// The text stays inside its string literal and is at most [`MAX_TEXT`] bytes.
/// The length is checked first, so a text of any size is refused before it is scanned.
fn literal(value: &str) -> anyhow::Result<String> {
    if value.len() > MAX_TEXT {
        anyhow::bail!("search text must be at most {MAX_TEXT} bytes");
    }
    if value.contains('\'') || value.contains('\\') || value.contains(';') {
        anyhow::bail!("search text");
    }
    Ok(value.to_string())
}

/// The page `search` returns and hydrates: the merged hits after `offset`, at most `k`.
fn page(found: Vec<Hit>, k: u32, offset: u32) -> Vec<Hit> {
    found
        .into_iter()
        .skip(offset as usize)
        .take(k as usize)
        .collect()
}

/// `FROM` the accepted id of every hit of the page, or `None` when there is none.
fn hydrate_sql(hits: &[Hit]) -> Option<String> {
    let ids = hits
        .iter()
        .map(|hit| hit.id.as_str())
        .filter(|id| accepted_rid(id))
        .collect::<Vec<_>>()
        .join(", ");
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "SELECT type::string(id) AS rid, doc_id, block_id, level, text, \
         type::thing('page', doc_id).title AS title, \
         type::thing('page', doc_id).git_path AS git_path \
         FROM {ids}"
    ))
}

async fn hydrate(
    router: &Router,
    ws: &str,
    hits: &[Hit],
    min_lsn: Option<i64>,
    timeout: Duration,
) -> anyhow::Result<HashMap<String, Hit>> {
    let Some(query) = hydrate_sql(hits) else {
        return Ok(HashMap::new());
    };
    let reply = router
        .read_set(&commit_set_id(ws), &query, None, min_lsn, timeout)
        .await
        .map_err(|err| anyhow::anyhow!(err))?;
    let mut out = HashMap::new();
    for row in rows(reply) {
        let Some(rid) = text_field(&row, "rid") else {
            continue;
        };
        out.insert(
            rid.clone(),
            Hit {
                id: rid,
                doc_id: text_field(&row, "doc_id").unwrap_or_default(),
                title: text_field(&row, "title").unwrap_or_default(),
                git_path: text_field(&row, "git_path").unwrap_or_default(),
                text: text_field(&row, "text").unwrap_or_default(),
                block_id: text_field(&row, "block_id").unwrap_or_default(),
                level: int_field(&row, "level"),
                score: 0.0,
                unverified: false,
            },
        );
    }
    Ok(out)
}

fn keep_or_drop(found: Vec<Hit>, graph: HashMap<String, Hit>) -> Vec<Hit> {
    found
        .into_iter()
        .filter_map(|hit| {
            let row = graph.get(&hit.id)?;
            Some(Hit {
                title: row.title.clone(),
                git_path: row.git_path.clone(),
                text: row.text.clone(),
                block_id: row.block_id.clone(),
                level: row.level,
                unverified: false,
                ..hit
            })
        })
        .collect()
}

fn merge_hits(mut found: Vec<Hit>) -> Vec<Hit> {
    found.sort_by(|a, b| {
        a.id.cmp(&b.id).then_with(|| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    found.dedup_by(|a, b| a.id == b.id);
    found.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    found
}

fn parse_hits(text: &str) -> Vec<Hit> {
    rows_of_text(text)
        .into_iter()
        .filter_map(|row| {
            let doc_id = text_field(&row, "doc_id")?;
            Some(Hit {
                id: text_field(&row, "rid").unwrap_or_else(|| doc_id.clone()),
                doc_id,
                title: text_field(&row, "title").unwrap_or_default(),
                git_path: text_field(&row, "git_path").unwrap_or_default(),
                text: text_field(&row, "text").unwrap_or_default(),
                block_id: text_field(&row, "block_id").unwrap_or_default(),
                level: int_field(&row, "level"),
                score: row.get("score").map(number).unwrap_or(0.0),
                unverified: false,
            })
        })
        .collect()
}

/// `exact`'s hits out of the commit set's reply: the rows `read_set`
/// converted, taken by value (scale-audit L12).
fn parse_exact(reply: Value) -> Vec<ExactHit> {
    rows(reply)
        .into_iter()
        .filter_map(|row| {
            Some(ExactHit {
                doc_id: text_field(&row, "doc_id")?,
                norm: text_field(&row, "norm").unwrap_or_default(),
            })
        })
        .collect()
}

/// The rows of one reply: an array of rows, or one row as an object. The
/// reply is taken by value; nothing is copied or parsed.
fn rows(reply: Value) -> Vec<Value> {
    match reply {
        Value::Array(rows) => rows,
        value @ Value::Object(_) => vec![value],
        _ => Vec::new(),
    }
}

/// The rows of `read_layout`'s text: one reply per shard, one per line.
fn rows_of_text(text: &str) -> Vec<Value> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .flat_map(rows)
        .collect()
}

fn number(value: &Value) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|n| n as f64))
        .or_else(|| value.as_u64().map(|n| n as f64))
        .unwrap_or(0.0)
}

fn int_field(row: &Value, name: &str) -> i64 {
    match row.get(name) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(text)) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

/// `table:key` or `table:['part', 'part']`, the form `type::string(id)` returns.
fn accepted_rid(id: &str) -> bool {
    let Some((table, key)) = id.split_once(':') else {
        return false;
    };
    is_name(table) && (is_name(key) || is_array_key(key))
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
}

fn is_array_key(key: &str) -> bool {
    let Some(inner) = key
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    let mut parts = inner.split(", ");
    let Some(first) = parts.next() else {
        return false;
    };
    is_quoted_name(first) && parts.all(|part| is_quoted_name(part) || is_integer(part))
}

fn is_quoted_name(part: &str) -> bool {
    let Some(inner) = part
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    else {
        return false;
    };
    !inner.is_empty() && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_integer(part: &str) -> bool {
    !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())
}

fn text_field(row: &Value, name: &str) -> Option<String> {
    match row.get(name)? {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        hydrate_sql, literal, page, rows, rows_of_text, search_sql, Hit, MAX_K, MAX_OFFSET,
        MAX_TEXT,
    };

    /// scale-audit L12: a reply is read by value (an array of rows, or one
    /// object row; anything else is no row), and the per-shard text
    /// `read_layout` still gives holds the same rows.
    #[test]
    fn rows_come_from_a_reply_or_from_the_layout_text() {
        let reply = serde_json::json!([{ "n": 1 }, { "n": 2 }]);
        assert_eq!(
            rows(reply.clone()),
            vec![serde_json::json!({ "n": 1 }), serde_json::json!({ "n": 2 })]
        );
        assert_eq!(
            rows(serde_json::json!({ "n": 1 })),
            vec![serde_json::json!({ "n": 1 })]
        );
        assert!(rows(serde_json::json!(1)).is_empty());
        assert!(rows(serde_json::Value::Null).is_empty());
        let text = format!(
            "{}\n {}\n 7 \n",
            serde_json::json!([{ "n": 1 }]),
            serde_json::json!({ "n": 2 })
        );
        assert_eq!(
            rows_of_text(&text),
            vec![serde_json::json!({ "n": 1 }), serde_json::json!({ "n": 2 })]
        );
        assert!(rows_of_text("").is_empty());
    }

    fn hit(n: usize) -> Hit {
        Hit {
            id: format!("heading:h{n}"),
            doc_id: format!("doc{n}"),
            title: String::new(),
            git_path: String::new(),
            text: String::new(),
            block_id: String::new(),
            level: 1,
            score: 1.0,
            unverified: false,
        }
    }

    /// review M17: nothing capped `k`, so `k = u32::MAX` was a `LIMIT 4294967295`.
    #[test]
    fn k_is_capped() {
        assert!(search_sql("word", MAX_K, 0).is_ok());
        let err = search_sql("word", 101, 0).expect_err("k = 101");
        assert!(
            format!("{err:#}").contains("k must be at most 100"),
            "{err:#}"
        );
    }

    #[test]
    fn offset_is_capped() {
        assert!(search_sql("word", 0, MAX_OFFSET).is_ok());
        let err = search_sql("word", 0, 1001).expect_err("offset = 1001");
        assert!(
            format!("{err:#}").contains("offset must be at most 1000"),
            "{err:#}"
        );
    }

    /// The deepest page: the `LIMIT` is `k + offset`, at most `1100`.
    #[test]
    fn limit_is_the_page() {
        let sql = search_sql("word", MAX_K, MAX_OFFSET).expect("at both caps");
        assert!(sql.ends_with("LIMIT 1100"), "{sql}");
        let sql = search_sql("word", 0, 0).expect("k = 0");
        assert!(sql.ends_with("LIMIT 1"), "{sql}");
    }

    /// `words` and the `norm` of an `exact` lookup both pass through `literal`.
    #[test]
    fn text_is_capped() {
        assert!(literal(&"a".repeat(MAX_TEXT)).is_ok());
        let err = literal(&"a".repeat(513)).expect_err("513 bytes");
        assert!(format!("{err:#}").contains("at most 512 bytes"), "{err:#}");
        assert!(search_sql(&"a".repeat(513), 10, 0).is_err());
    }

    /// The hydrate batch is the page: the merged hits after `skip(offset).take(k)`,
    /// so it holds at most `k` ids whatever the search returned.
    #[test]
    fn hydrate_batch_is_the_page() {
        let found = page((0..250).map(hit).collect(), MAX_K, 10);
        assert_eq!(found.len(), 100);
        let sql = hydrate_sql(&found).expect("every id is accepted");
        assert_eq!(sql.matches("heading:").count(), 100, "{sql}");
        let found = page((0..5).map(hit).collect(), MAX_K, 5);
        assert!(found.is_empty());
        assert!(hydrate_sql(&found).is_none());
    }
}

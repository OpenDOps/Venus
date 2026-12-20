//! Deterministic bodies. The layer refuses raw SurrealQL that would not
//! replay to the same rows.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use anyhow::{bail, Context};
use serde_json::{Map, Value};
use std::sync::OnceLock;

/// Statements plus the parameters they close over. Built, never hand-written.
#[derive(Debug, Clone, Default)]
pub struct Body {
    statements: Vec<String>,
    params: Map<String, Value>,
    /// Statement indices where `split_bytes` is allowed to cut (document
    /// boundaries, review H8 / D3). Empty means any statement boundary.
    boundaries: Vec<usize>,
    /// The rendered statements, the digest and the body rule's verdict, each
    /// built once per body however many copies it is sent to (scale-audit
    /// M13). Every method that changes the statements or the parameters
    /// resets them ([`Body::invalidate`]).
    sql: OnceLock<String>,
    digest: OnceLock<String>,
    rule: OnceLock<Result<(), String>>,
    /// The byte lengths `split_bytes` and `commit_chunks` ask per item and
    /// per piece, counted once by a walk that allocates nothing (scale-audit
    /// L12): no body is serialised to be measured.
    sizes: OnceLock<Sizes>,
}

/// What a body measures: its statements' text, its parameters as the JSON
/// `serde_json` writes them, and its statements as the JSON strings they are
/// inside `logged()`.
#[derive(Clone, Copy, Debug, Default)]
struct Sizes {
    sql: usize,
    params_json: usize,
    statements_json: usize,
}

impl PartialEq for Body {
    fn eq(&self, other: &Self) -> bool {
        self.statements == other.statements && self.params == other.params
    }
}

impl Eq for Body {}

/// SurrealDB 2.x answers `UPSERT`, `UPDATE`, `RELATE`, `INSERT` and `CREATE`
/// with the rows they wrote when they run outside a transaction, as a
/// refill's or a replay's body does (checked on the compose image's 2.7.0);
/// with the clause each answers an empty array. The clause ends every such
/// write the builder emits; `DELETE` answers an empty array by default and
/// keeps its text (scale-audit M13).
const RETURN_NONE: &str = " RETURN NONE";

/// The statement heads whose statement `statement()` appends [`RETURN_NONE`] to.
const WRITE_HEADS: &[&str] = &["upsert", "update", "relate", "insert", "create"];

impl Body {
    pub fn new() -> Self {
        Self::default()
    }

    /// `upsert` for an id built from text the caller was given. A malformed
    /// id is an error (`record id …`), so that caller fails its own unit of
    /// work instead of panicking (review M6).
    pub fn try_upsert(self, id: &str, content: Value) -> anyhow::Result<Self> {
        let mut body = self;
        body.invalidate();
        let name = body.bind(content);
        let id = record_id(id)?;
        body.statements
            .push(format!("UPSERT {id} CONTENT ${name}{RETURN_NONE};"));
        Ok(body)
    }

    /// `upsert` for an id written by hand. A malformed id is a programming
    /// error: it panics.
    pub fn upsert(self, id: &str, content: Value) -> Self {
        self.try_upsert(id, content).expect("record id")
    }

    /// `delete` for an id built from text the caller was given (review M6).
    pub fn try_delete(self, id: &str) -> anyhow::Result<Self> {
        let mut body = self;
        body.invalidate();
        let id = record_id(id)?;
        body.statements.push(format!("DELETE {id};"));
        Ok(body)
    }

    /// `delete` for an id written by hand. A malformed id panics.
    pub fn delete(self, id: &str) -> Self {
        self.try_delete(id).expect("record id")
    }

    /// `delete_range` for a table name built from text the caller was given.
    pub fn try_delete_range(self, table: &str, from: i64, to: i64) -> anyhow::Result<Self> {
        let mut body = self;
        body.invalidate();
        let table = ident(table)?;
        body.statements
            .push(format!("DELETE {table}:{from}..={to};"));
        Ok(body)
    }

    /// `delete_range` for a table name written by hand. A malformed name panics.
    pub fn delete_range(self, table: &str, from: i64, to: i64) -> Self {
        self.try_delete_range(table, from, to).expect("table name")
    }

    /// `insert_relation` for ids built from text the caller was given.
    pub fn try_insert_relation(
        self,
        id: &str,
        inn: &str,
        out: &str,
        content: Value,
    ) -> anyhow::Result<Self> {
        let mut body = self;
        body.invalidate();
        let id = record_id(id)?;
        let inn = record_id(inn)?;
        let out = record_id(out)?;
        let name = body.bind(content);
        body.statements.push(format!(
            "RELATE {inn}->{id}->{out} CONTENT ${name}{RETURN_NONE};"
        ));
        Ok(body)
    }

    /// `insert_relation` for ids written by hand. A malformed id panics.
    pub fn insert_relation(self, id: &str, inn: &str, out: &str, content: Value) -> Self {
        self.try_insert_relation(id, inn, out, content)
            .expect("record id")
    }

    /// The alphabet of one part of a record id inside an array key, such as
    /// the block id of `heading:['doc', 'h-2']`: letters, digits, `_`, and `-`.
    /// The record-id parser accepts these parts, and a caller that builds an
    /// id from text it was given (a block id) validates that text here. The
    /// decision is made once (review M6).
    pub fn is_id_part(part: &str) -> bool {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }

    /// Rendered statements. Parameters stay bound, not interpolated.
    pub fn sql(&self) -> String {
        self.sql_text().to_string()
    }

    /// The rendered statements, built once per body (scale-audit M13): the
    /// rule, the script and the wire text read one text for every copy.
    pub(crate) fn sql_text(&self) -> &str {
        self.sql.get_or_init(|| self.statements.join("\n"))
    }

    pub fn params(&self) -> &Map<String, Value> {
        &self.params
    }

    /// The statements as the log row's `body.statements`. The row's
    /// `body.params` is built on the server from the parameters the body's
    /// own statements already bind (scale-audit M13), so the request carries
    /// each parameter once.
    pub(crate) fn statements_value(&self) -> Value {
        Value::Array(
            self.statements
                .iter()
                .map(|statement| Value::String(statement.clone()))
                .collect(),
        )
    }

    /// Object stored in a log row or an item row: the statements and their
    /// parameters. One copy of the body's bytes, counted (scale-audit L12).
    pub fn logged(&self) -> Value {
        note_body_copies(usize::from(!self.statements.is_empty()));
        serde_json::json!({
            "statements": self.statements,
            "params": self.params,
        })
    }

    /// The body rule ([`accept_sql`]) on this body, run once per body however
    /// many times it is asked (scale-audit M13): `Writer::write` asks before
    /// the entry is issued, every copy's send asks again.
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        match self
            .rule
            .get_or_init(|| accept_sql(self.sql_text()).map_err(|err| format!("{err:#}")))
        {
            Ok(()) => Ok(()),
            Err(text) => bail!("{text}"),
        }
    }

    /// Drop what was built from the statements and the parameters.
    fn invalidate(&mut self) {
        self.sql = OnceLock::new();
        self.digest = OnceLock::new();
        self.rule = OnceLock::new();
        self.sizes = OnceLock::new();
    }

    /// Rebuild a body that was stored in a log row or an item row. A value
    /// that is not an object holding a list of statements is refused, and so
    /// are parameters that are not an object: the caller never gets an empty
    /// body in place of the stored one (review H3).
    pub fn from_logged(value: &Value) -> anyhow::Result<Self> {
        let Some(statements) = value.get("statements").and_then(|v| v.as_array()) else {
            bail!("logged body has no statements");
        };
        let statements = statements
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .context("logged statement is not a string")
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        // A body stored without parameters reads `NONE`, which `SELECT *`
        // leaves out.
        let params = match value.get("params") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(params)) => params.clone(),
            Some(_) => bail!("logged params are not an object"),
        };
        Ok(Self {
            statements,
            params,
            boundaries: Vec::new(),
            ..Self::default()
        })
    }

    /// Digest of the logged body: xxh3 over the statements and the
    /// parameters, 16 hex digits. Stored on the `_repl_log` row by the writer
    /// and compared by the guard's `already` branch, so a second body at the
    /// same `(lsn, fence)` cannot pass as already applied. The parameters
    /// enter with their keys sorted, at every depth: a body read back from a
    /// log row comes in the store's order, not the writer's.
    pub fn digest(&self) -> String {
        self.digest_text().to_string()
    }

    /// The digest, built once per body (scale-audit M13).
    pub(crate) fn digest_text(&self) -> &str {
        self.digest.get_or_init(|| {
            let params = sorted(&Value::Object(self.params.clone()));
            let bytes = serde_json::to_vec(&serde_json::json!([self.statements, params]))
                .unwrap_or_default();
            format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&bytes))
        })
    }

    /// One statement that already passes the body rule. A write that ends the
    /// text gets `RETURN NONE` (scale-audit M13) unless it already carries a
    /// `RETURN`, `TIMEOUT` or `PARALLEL` clause, after which the clause would
    /// not parse; a `LET`, a `FOR` block or a `SELECT` cannot take the clause
    /// and is kept as written.
    pub fn statement(mut self, sql: &str) -> anyhow::Result<Self> {
        self.invalidate();
        let sql = sql.trim().trim_end_matches(';').trim();
        if sql.is_empty() {
            bail!("empty statement");
        }
        accept_sql(sql)?;
        let stripped = strip_string_literals(sql);
        let mut parts = split_top_level_statements(&stripped);
        parts.retain(|part| !part.trim().is_empty());
        for part in &parts {
            let head = part.split_whitespace().next().unwrap_or("");
            if head.eq_ignore_ascii_case("define") || head.eq_ignore_ascii_case("remove") {
                bail!("statement refuses DDL; use Body::define");
            }
        }
        let last = parts
            .last()
            .copied()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let head = last.split_whitespace().next().unwrap_or("");
        let write = WRITE_HEADS.contains(&head);
        let own_clause = ["return", "timeout", "parallel"]
            .iter()
            .any(|word| has_standalone_word(&last, word));
        let clause = if write && !own_clause {
            RETURN_NONE
        } else {
            ""
        };
        self.statements.push(format!("{sql}{clause};"));
        Ok(self)
    }

    /// A schema change. Only `DEFINE` and `REMOVE` statements.
    pub fn define(mut self, sql: &str) -> anyhow::Result<Self> {
        self.invalidate();
        for part in sql.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let head = part.split_whitespace().next().unwrap_or("");
            if !head.eq_ignore_ascii_case("define") && !head.eq_ignore_ascii_case("remove") {
                bail!("define refuses a non-DDL statement");
            }
            if head.eq_ignore_ascii_case("remove") {
                check_remove_target(part)?;
            }
            accept_sql(part)?;
            self.statements.push(format!("{part};"));
        }
        Ok(self)
    }

    /// Mark the end of one document/unit so `split_bytes` cuts only at marked
    /// boundaries and never splits one document's `DELETE` and `UPSERT` across
    /// chunks (review H8 / D3).
    pub fn boundary(mut self) -> Self {
        let pos = self.statements.len();
        if pos > 0 && self.boundaries.last().copied() != Some(pos) {
            self.boundaries.push(pos);
        }
        self
    }

    /// Splice another body, rebinding its parameters so names do not clash.
    /// The other body is cloned; a body the caller no longer needs goes in
    /// with [`Body::append_body`], which copies nothing.
    pub fn append(self, other: &Body) -> Self {
        note_body_copies(usize::from(!other.is_empty()));
        self.append_body(other.clone())
    }

    /// [`Body::append`] for a body taken by value: its parameters are moved,
    /// not copied (scale-audit L12). Only the statements are rebuilt, their
    /// parameter names renamed.
    pub fn append_body(mut self, other: Body) -> Self {
        self.invalidate();
        let base = self.statements.len();
        let mut map = std::collections::HashMap::new();
        for (key, value) in other.params {
            let bound = self.bind(value);
            map.insert(key, bound);
        }
        for statement in other.statements {
            self.statements.push(rename_params(&statement, &map));
        }
        for &b in &other.boundaries {
            let pos = base + b;
            if pos > 0 && self.boundaries.last().copied() != Some(pos) {
                self.boundaries.push(pos);
            }
        }
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    pub(crate) fn statements(&self) -> &[String] {
        &self.statements
    }

    /// The statements' text plus the parameters as JSON: what an entry
    /// measures against the entry limit. Counted once per body by a walk
    /// that allocates nothing (scale-audit L12); `split_bytes` and
    /// `commit_chunks` ask per item and per piece.
    pub(crate) fn byte_len(&self) -> u32 {
        let sizes = self.sizes();
        sizes
            .sql
            .saturating_add(sizes.params_json)
            .min(u32::MAX as usize) as u32
    }

    /// The bytes `logged()` serialises to: what `pack_items` caps a pack by.
    /// Counted like [`Body::byte_len`].
    pub(crate) fn logged_len(&self) -> u32 {
        let sizes = self.sizes();
        // Around the two parts: `{`, `"statements":`, `,`, `"params":`, `}`,
        // whichever order `json!` writes the keys in.
        const LOGGED_AROUND: usize = 1 + 13 + 1 + 9 + 1;
        sizes
            .statements_json
            .saturating_add(sizes.params_json)
            .saturating_add(LOGGED_AROUND)
            .min(u32::MAX as usize) as u32
    }

    fn sizes(&self) -> &Sizes {
        self.sizes.get_or_init(|| Sizes {
            sql: self
                .statements
                .iter()
                .fold(0, |n, statement| n.saturating_add(statement.len())),
            params_json: object_len(&self.params),
            // `[`, each statement as a JSON string, a comma between, `]`.
            statements_json: self
                .statements
                .iter()
                .enumerate()
                .map(|(at, statement)| {
                    usize::from(at > 0)
                        .saturating_add(2)
                        .saturating_add(escaped_len(statement))
                })
                .fold(2, usize::saturating_add),
        })
    }

    /// Cut a body into pieces that each fit `max_bytes`. When document
    /// boundaries have been marked with `boundary()`, cuts only occur at those
    /// boundaries so one document's `DELETE` and `UPSERT` stay in the same
    /// chunk (review H8 / D3). One unit that is already larger is left whole
    /// so the cut cannot spin.
    pub(crate) fn split_bytes(self, max_bytes: u32) -> Vec<Body> {
        if self.statements.is_empty() || self.byte_len() <= max_bytes {
            return if self.statements.is_empty() {
                Vec::new()
            } else {
                vec![self]
            };
        }
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        if self.boundaries.is_empty() {
            for i in 0..self.statements.len() {
                ranges.push(i..i + 1);
            }
        } else {
            let mut start = 0;
            for &end in &self.boundaries {
                let end = end.min(self.statements.len());
                if end > start {
                    ranges.push(start..end);
                    start = end;
                }
            }
            if start < self.statements.len() {
                ranges.push(start..self.statements.len());
            }
        }
        let mut out = Vec::new();
        let mut current = Body::new();
        let mut current_bytes = 0_u32;
        for range in ranges {
            let one = extract_statements(&self, &self.statements[range]);
            let rename_pad = (one.params.len().saturating_mul(8)).min(u32::MAX as usize) as u32;
            let one_bytes = one.byte_len().saturating_add(rename_pad);
            let joined = current_bytes.saturating_add(one_bytes).saturating_add(1);
            if !current.statements.is_empty() && joined > max_bytes {
                out.push(std::mem::take(&mut current));
                current_bytes = 0;
            }
            if current.statements.is_empty() {
                current = one;
                current_bytes = one_bytes;
            } else {
                current = current.append_body(one);
                current_bytes = current_bytes.saturating_add(one_bytes).saturating_add(1);
            }
        }
        if !current.statements.is_empty() {
            out.push(current);
        }
        out
    }

    pub(crate) fn bind_value(&mut self, value: Value) -> String {
        self.bind(value)
    }

    fn bind(&mut self, value: Value) -> String {
        self.invalidate();
        let name = format!("p{}", self.params.len());
        self.params.insert(name.clone(), value);
        name
    }
}

// How many times the body rule ran on this thread: once per body, however
// many copies it is sent to (scale-audit M13). Fault builds only. A test's
// `#[tokio::test]` runtime is single-threaded, so every send of its writer
// runs on the test's own thread and two reads of this bracket exactly what
// that writer did; another test's leftovers run on their own threads.
#[cfg(feature = "fault")]
thread_local! {
    static RULE_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "fault")]
pub(crate) fn accept_sql_calls() -> u64 {
    RULE_RUNS.with(|runs| runs.get())
}

// How many times a body's bytes were copied on this thread: the value
// `logged()` builds, a serialisation taken only to measure, the parameters of
// a body appended by reference, an item cloned on its way to a shard
// (scale-audit L12). Fault builds only, per thread like `RULE_RUNS`: the
// layout's chunking, grouping, packing and shard-body functions run on the
// caller's thread.
#[cfg(feature = "fault")]
thread_local! {
    static BODY_COPIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count `copies` copies of a body's bytes (scale-audit L12). Nothing is
/// counted in a build without `fault`.
#[inline]
pub(crate) fn note_body_copies(copies: usize) {
    #[cfg(feature = "fault")]
    BODY_COPIES.with(|counted| counted.set(counted.get() + copies as u64));
    #[cfg(not(feature = "fault"))]
    let _ = copies;
}

/// The copies of body bytes counted on this thread so far (fault builds;
/// the tests are its only readers).
#[cfg(feature = "fault")]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn body_copies() -> u64 {
    BODY_COPIES.with(|copies| copies.get())
}

/// Refuse a body that would not give the same result on every copy.
/// Builder output passes. Nothing is sent when this returns an error.
pub fn accept_sql(sql: &str) -> anyhow::Result<()> {
    #[cfg(feature = "fault")]
    RULE_RUNS.with(|runs| runs.set(runs.get() + 1));
    reject_repl_tables(sql)?;
    let stripped = strip_string_literals(sql);
    let lower = stripped.to_ascii_lowercase();
    for part in split_top_level_statements(&stripped) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let head = part
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match head.as_str() {
            "upsert" | "update" | "delete" | "relate" | "select" | "let" | "if" | "for"
            | "throw" | "define" => {}
            "remove" => check_remove_target(part)?,
            "insert" => {
                if !part.contains(':') {
                    bail!("body refuses INSERT without an id");
                }
            }
            _ => bail!("body refuses statement starting with {head}"),
        }
    }
    if lower.contains("rand::") {
        bail!("body refuses rand::");
    }
    if lower.contains("time::now") {
        bail!("body refuses time::now");
    }
    if stripped.contains("+=") {
        bail!("body refuses +=");
    }
    if stripped.contains("-=") {
        bail!("body refuses -=");
    }
    if lower.contains("array::append(") {
        bail!("body refuses array::append");
    }
    if has_self_mutation(&lower) {
        bail!("body refuses non-idempotent self-update");
    }
    if create_without_id(&stripped) {
        bail!("body refuses CREATE without an id");
    }
    for word in ["commit", "cancel", "begin", "return"] {
        if statement_keyword(&lower, word) {
            bail!("body refuses {word}");
        }
    }
    if has_standalone_word(&lower, "sleep") {
        bail!("body refuses sleep");
    }
    for var in ["$session", "$auth", "$token", "$scope"] {
        if has_session_var(&lower, var) {
            bail!("body refuses {var}");
        }
    }
    Ok(())
}

/// Replace the interior of single- and double-quoted string literals with
/// spaces so keyword, operator, and statement-split checks do not false-positive
/// on string values.
fn strip_string_literals(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in sql.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
                out.push(' ');
            } else if ch == '\\' {
                escaped = true;
                out.push(' ');
            } else if ch == q {
                quote = None;
                out.push(ch);
            } else {
                out.push(' ');
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out
}

/// `REMOVE` is allowed only for schema objects (`TABLE`, `INDEX`, `FIELD`,
/// `EVENT`), never `DATABASE` or `NAMESPACE`.
fn check_remove_target(part: &str) -> anyhow::Result<()> {
    let kind = part.split_whitespace().nth(1).unwrap_or("");
    if !matches!(
        kind.to_ascii_lowercase().as_str(),
        "table" | "index" | "field" | "event"
    ) {
        bail!("body refuses REMOVE {kind}");
    }
    Ok(())
}

fn has_session_var(lower: &str, var: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(var) {
        let abs = from + pos;
        let after = abs + var.len();
        let after_ok =
            after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
        if after_ok {
            return true;
        }
        from = after;
    }
    false
}

/// Split a string-stripped SQL body on `;` at brace depth 0 so statements
/// inside `FOR ... { ...; }` or `IF ... { ...; }` are not split from their
/// closing brace.
fn split_top_level_statements(stripped: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (idx, ch) in stripped.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                parts.push(&stripped[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < stripped.len() {
        parts.push(&stripped[start..]);
    }
    parts
}

fn has_standalone_word(lower: &str, word: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(word) {
        let abs = from + pos;
        let before_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let after = abs + word.len();
        let after_ok =
            after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
        if before_ok && after_ok {
            return true;
        }
        from = after;
    }
    false
}

/// Refuse non-idempotent self-updates such as `SET n = n + 1` or `n = n - 1`.
fn has_self_mutation(lower: &str) -> bool {
    let mut tokens: Vec<&str> = Vec::new();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(&lower[start..i]);
        } else if matches!(b, b'=' | b'+' | b'-' | b',' | b';') {
            tokens.push(&lower[i..i + 1]);
            i += 1;
        } else {
            i += 1;
        }
    }
    for win in tokens.windows(4) {
        if win[1] == "=" && win[0] == win[2] && matches!(win[3], "+" | "-") {
            return true;
        }
    }
    false
}

const REPL_TABLES: &[&str] = &["_repl", "_repl_log"];
const RESERVED_TABLES: &[&str] = &[
    "_repl",
    "_repl_log",
    "_layout",
    "_layout_item",
    "_layout_commit",
    "_layout_rids",
];

/// Refuse a statement whose target names `_repl` or `_repl_log` (review H5).
pub(crate) fn reject_repl_tables(sql: &str) -> anyhow::Result<()> {
    reject_tables(sql, REPL_TABLES)
}

/// Refuse a statement whose target names any replication or layout table
/// (`_repl`, `_repl_log`, `_layout`, `_layout_item`, `_layout_commit`,
/// `_layout_rids`) (review H5).
pub(crate) fn reject_reserved_tables(sql: &str) -> anyhow::Result<()> {
    reject_tables(sql, RESERVED_TABLES)
}

/// Apply the `Body::define` head rule to logged DDL and refuse reserved tables
/// (review H5).
pub(crate) fn accept_define_sql(sql: &str) -> anyhow::Result<()> {
    for part in sql.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let head = part.split_whitespace().next().unwrap_or("");
        if !head.eq_ignore_ascii_case("define") && !head.eq_ignore_ascii_case("remove") {
            bail!("define refuses a non-DDL statement");
        }
        if head.eq_ignore_ascii_case("remove") {
            check_remove_target(part)?;
        }
    }
    reject_reserved_tables(sql)
}

fn reject_tables(sql: &str, tables: &[&str]) -> anyhow::Result<()> {
    for part in sql.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut tokens = part.split_whitespace();
        let Some(head) = tokens.next() else {
            continue;
        };
        // `fenced_body` reads `_repl:state` in a `LET $sf = (SELECT ...)`
        // statement; allow read-only `LET` statements.
        if head.eq_ignore_ascii_case("let") {
            continue;
        }
        for token in tokens.take(6) {
            if matches!(
                token.to_ascii_lowercase().as_str(),
                "set" | "content" | "where" | "return" | "values" | "merge" | "patch"
            ) {
                break;
            }
            if let Some(table) = token_table_name(token) {
                if tables.contains(&table.as_str()) {
                    bail!("body refuses reserved table {table}");
                }
            }
        }
    }
    Ok(())
}

/// Extract a candidate table name from a SurrealQL statement token, handling
/// `table:key`, quoted identifiers, and `type::thing('table', ...)` /
/// `type::record('table', ...)`.
fn token_table_name(token: &str) -> Option<String> {
    let lower = token.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("type::thing(")
        .or_else(|| lower.strip_prefix("type::record("))
    {
        let first = rest.split(',').next().unwrap_or(rest);
        let name =
            first.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | '⟨' | '⟩' | ')' | ';'));
        let name = name.split(':').next().unwrap_or(name);
        return (!name.is_empty()).then(|| name.to_string());
    }
    let trimmed = lower
        .trim_matches(|c: char| matches!(c, '`' | '⟨' | '⟩' | '\'' | '"' | '(' | ')' | ',' | ';'));
    let name = trimmed.split(':').next().unwrap_or(trimmed);
    let name = name.trim_matches(|c: char| matches!(c, '`' | '⟨' | '⟩' | '\'' | '"'));
    (!name.is_empty()).then(|| name.to_string())
}

/// `COMMIT`, `CANCEL`, and `BEGIN` close or open the guarded transaction.
/// A field named `commit` is still allowed.
fn statement_keyword(lower: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = lower[from..].find(word) {
        let abs = from + pos;
        let before = lower[..abs].chars().rev().find(|c| !c.is_whitespace());
        let before_ok = matches!(before, None | Some(';') | Some('{'));
        let after = lower[abs + word.len()..].chars().next();
        let after_ok = match after {
            None => true,
            Some(c) if c.is_whitespace() || c == ';' || c == '{' => true,
            _ => false,
        };
        if before_ok && after_ok {
            return true;
        }
        from = abs + word.len();
    }
    false
}

fn create_without_id(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while let Some(pos) = lower[i..].find("create") {
        let abs = i + pos;
        let before_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let after = abs + "create".len();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            let rest = sql[after..].trim_start();
            let token = rest
                .split(|c: char| c.is_whitespace() || c == ';' || c == '(' || c == ',')
                .find(|t| !t.is_empty())
                .unwrap_or("");
            if !token.contains(':') {
                return true;
            }
        }
        i = after.max(i + 1);
    }
    false
}

/// One statement, with only the parameters it names. Collects `$name` tokens in
/// one scan and looks them up in `source.params` instead of scanning for every
/// parameter key.
fn extract_statements(source: &Body, statements: &[String]) -> Body {
    let mut body = Body::new();
    let mut map = std::collections::HashMap::new();
    for statement in statements {
        let mut rest = statement.as_str();
        while let Some(at) = rest.find('$') {
            let tail = &rest[at + 1..];
            let len = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(tail.len());
            let name = &tail[..len];
            if !name.is_empty() && !map.contains_key(name) {
                if let Some(value) = source.params.get(name) {
                    let bound = body.bind(value.clone());
                    map.insert(name.to_string(), bound);
                }
            }
            rest = &tail[len..];
        }
    }
    for statement in statements {
        let rewritten = if map.is_empty() {
            statement.clone()
        } else {
            rename_params(statement, &map)
        };
        body.statements.push(rewritten);
    }
    body
}

/// Rename every `$name` in one pass. Each token is read whole, so `$p1` is not
/// the prefix of `$p10`, and a new name is never renamed again: renaming one
/// key at a time would turn `$p0 → $p1` and then that `$p1 → $p2`.
fn rename_params(sql: &str, map: &std::collections::HashMap<String, String>) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let len = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(tail.len());
        let name = &tail[..len];
        out.push('$');
        out.push_str(map.get(name).map(String::as_str).unwrap_or(name));
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

/// The same JSON with every object's keys in sorted order. `serde_json` maps
/// keep the order keys were inserted in, which is the writer's for a body it
/// built and the store's for one read back from a row.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for key in keys {
                out.insert(key.clone(), sorted(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The bytes `serde_json` writes for `value`, compact: counted, never
/// written (scale-audit L12). Exactly `to_vec(value).len()`, by the rules
/// `serde_json` escapes by: `"` and `\` as two bytes, the five escapes it
/// writes short (`\b`, `\f`, `\n`, `\r`, `\t`) as two, every other control
/// character as `\u00XX`, and everything else as its UTF-8. A number is its
/// `Display` text, which `itoa` and `zmij` format into a stack buffer.
fn json_len(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(number) => number_len(number),
        Value::String(text) => escaped_len(text).saturating_add(2),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(at, item)| usize::from(at > 0).saturating_add(json_len(item)))
            .fold(2, usize::saturating_add),
        Value::Object(map) => object_len(map),
    }
}

/// The bytes of a JSON object: `{`, each `"key":value`, a comma between, `}`.
fn object_len(map: &Map<String, Value>) -> usize {
    map.iter()
        .enumerate()
        .map(|(at, (key, value))| {
            usize::from(at > 0)
                .saturating_add(escaped_len(key))
                .saturating_add(3)
                .saturating_add(json_len(value))
        })
        .fold(2, usize::saturating_add)
}

fn escaped_len(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '"' | '\\' | '\u{08}' | '\u{0c}' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .fold(0, usize::saturating_add)
}

/// The digits `serde_json` writes for `number`: its `Display` text, written
/// into a stack buffer. A JSON number is at most 24 bytes; a longer text
/// would only leave the count at the buffer's size.
fn number_len(number: &serde_json::Number) -> usize {
    struct Digits {
        buf: [u8; 64],
        len: usize,
    }
    impl std::fmt::Write for Digits {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            let end = self.len + text.len();
            if end > self.buf.len() {
                return Err(std::fmt::Error);
            }
            self.buf[self.len..end].copy_from_slice(text.as_bytes());
            self.len = end;
            Ok(())
        }
    }
    let mut digits = Digits {
        buf: [0; 64],
        len: 0,
    };
    let _ = std::fmt::Write::write_fmt(&mut digits, format_args!("{number}"));
    digits.len
}

fn record_id(id: &str) -> anyhow::Result<String> {
    if !is_record_id(id) {
        bail!("record id must be table:key, got {id}");
    }
    Ok(id.to_string())
}

fn ident(name: &str) -> anyhow::Result<String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("table name must be letters, digits or `_`, got {name}");
    }
    Ok(name.to_string())
}

fn is_record_id(id: &str) -> bool {
    let Some((table, key)) = id.split_once(':') else {
        return false;
    };
    is_name(table) && (is_key(key) || is_array_key(key))
}

/// A bare key: letters, digits, and `_`. A `-` ends the key, so an id built
/// from a block id is an array key.
fn is_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
}

/// `['doc', 'h1']` or `['doc', 'h1', 'uuid', 0]`. Parts are id parts
/// ([`Body::is_id_part`]) or integers.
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
    Body::is_id_part(inner)
}

fn is_integer(part: &str) -> bool {
    !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::Body;
    use serde_json::json;

    /// The target already holds fewer parameters than the appended body, so a
    /// rename to `$p1` must not be renamed again to `$p2`.
    #[test]
    fn append_does_not_chain_renames() {
        let mut target = Body::new();
        target.bind_value(json!("first"));
        let other = Body::new()
            .upsert("row:a", json!({"v": "a"}))
            .upsert("row:b", json!({"v": "b"}));
        let joined = target.append(&other);
        for (row, value) in [("row:a", "a"), ("row:b", "b")] {
            let statement = joined
                .statements
                .iter()
                .find(|s| s.contains(row))
                .expect(row);
            let name = statement
                .split('$')
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            assert_eq!(joined.params()[name], json!({"v": value}), "{statement}");
        }
    }

    /// scale-audit L12: `append_body` takes the other body by value and
    /// renames its parameters as `append` does; nothing of the other body's
    /// parameters is copied, and the cloning form gives the same body.
    #[cfg(feature = "fault")]
    #[test]
    fn append_body_moves_the_other_body_and_renames_its_parameters() {
        let make = || {
            Body::new()
                .upsert("row:a", json!({"v": "a"}))
                .upsert("row:b", json!({"v": "b"}))
        };
        let mut target = Body::new();
        target.bind_value(json!("first"));
        let before = crate::body::body_copies();
        let joined = target.append_body(make());
        assert_eq!(crate::body::body_copies() - before, 0, "append_body copies");
        for (row, value) in [("row:a", "a"), ("row:b", "b")] {
            let statement = joined
                .statements
                .iter()
                .find(|s| s.contains(row))
                .expect(row);
            let name = statement
                .split('$')
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            assert_eq!(joined.params()[name], json!({"v": value}), "{statement}");
        }
        let mut again = Body::new();
        again.bind_value(json!("first"));
        let by_reference = again.append(&make());
        assert_eq!(by_reference.params(), joined.params());
        assert_eq!(by_reference.sql_text(), joined.sql_text());
    }

    /// scale-audit L12: `byte_len` and `logged_len` are counted by a walk
    /// that allocates nothing and copy nothing, and equal what was serialised
    /// to measure before: the statements' text plus `to_vec(params)`, and
    /// `logged().to_string()`.
    #[cfg(feature = "fault")]
    #[test]
    fn byte_len_and_logged_len_are_the_serialisation_and_copy_nothing() {
        let mut bodies = vec![Body::new()];
        for f in [
            0.0,
            -0.0,
            1.0,
            0.1,
            -2.5,
            1e15,
            1e16,
            1e300,
            1e-7,
            5e-324,
            f64::MAX,
            f64::MIN_POSITIVE,
            2.2250738585072014e-308,
            std::f64::consts::PI,
            std::f64::consts::E,
            0.1_f64 + 0.2,
        ] {
            bodies.push(Body::new().upsert("row:f", json!({ "f": f })));
        }
        bodies.push(Body::new().upsert(
            "row:1",
            json!({
                "s": "quote \" backslash \\ newline \n tab \t ctrl \u{1f} del \u{7f} unicode é☃ 😀 slash / 'single'",
                "i": i64::MIN, "u": u64::MAX, "neg": -3, "zero": 0,
                "arr": [1, [2, 3], [], [[[]]]],
                "obj": { "a": {}, "b": null, "c": true, "d": false, "": "", "\"k\"": 1 },
                "nested": { "x": [{ "y": [null, "z"] }] },
            }),
        ));
        bodies.push(
            Body::new()
                .upsert("row:2", json!({ "p": "x".repeat(1000) }))
                .boundary()
                .upsert("row:3", json!({ "q": ["a", "b"] })),
        );
        bodies.push(
            Body::new()
                .statement("LET $s = \"quote \\ back\";")
                .expect("let")
                .upsert("row:4", json!({ "n": 1 }))
                .append_body(Body::new().upsert("row:5", json!({ "m": [1.0, -2.5] }))),
        );
        for body in &bodies {
            let serialised = body.statements.iter().map(String::len).sum::<usize>()
                + serde_json::to_vec(&body.params).unwrap().len();
            let before = crate::body::body_copies();
            assert_eq!(body.byte_len() as usize, serialised, "{:?}", body.params);
            let logged = body.logged().to_string().len();
            assert_eq!(body.logged_len() as usize, logged, "{:?}", body.params);
            assert_eq!(
                crate::body::body_copies() - before,
                u64::from(!body.statements.is_empty()),
                "only the test's own logged() copies; measuring copies nothing"
            );
            assert_eq!(body.byte_len() as usize, serialised, "asked twice");
        }
        // A builder method resets the counts.
        let mut body = Body::new().upsert("row:1", json!({ "n": 1 }));
        let small = body.byte_len();
        body = body.upsert("row:2", json!({ "pad": "x".repeat(100) }));
        let serialised = body.statements.iter().map(String::len).sum::<usize>()
            + serde_json::to_vec(&body.params).unwrap().len();
        assert!(body.byte_len() > small);
        assert_eq!(body.byte_len() as usize, serialised);
    }

    /// review H3: a logged body whose `params` is not an object is refused,
    /// not read as a body with no parameters.
    #[test]
    fn logged_params_must_be_an_object() {
        let err = Body::from_logged(
            &json!({"statements": ["UPSERT row:1 SET n = $p0;"], "params": "garbage"}),
        )
        .expect_err("params that are not an object were read as none");
        assert!(format!("{err:#}").contains("params"), "{err:#}");
    }

    #[test]
    fn an_array_record_id_is_written_as_given() {
        let heading = Body::new().upsert("heading:['doca', 'h1']", json!({"text": "a"}));
        assert!(heading.sql().contains("UPSERT heading:['doca', 'h1']"));
        let mention = Body::new().upsert("mention:['doca', 'h1', 'uuid', 0]", json!({}));
        assert!(mention
            .sql()
            .contains("UPSERT mention:['doca', 'h1', 'uuid', 0]"));
    }

    /// review M6: a block id with a `-` is an id part inside an array key. A
    /// part outside the alphabet, a `-` in a bare key, and a malformed table
    /// name are errors from the checked builders, not panics.
    #[test]
    fn an_id_part_takes_a_dash_and_the_checked_builders_refuse_the_rest() {
        for part in ["h1", "h-2", "getting_started", "H_1-a"] {
            assert!(Body::is_id_part(part), "{part}");
        }
        for part in ["", "h.2", "h 2", "h/2", "h'2"] {
            assert!(!Body::is_id_part(part), "{part}");
        }
        let dash = Body::new()
            .try_upsert("heading:['doca', 'h-2']", json!({"text": "a"}))
            .expect("a dash inside an array key");
        assert!(dash.sql().contains("UPSERT heading:['doca', 'h-2']"));
        let dot = Body::new()
            .try_upsert("heading:['doca', 'h.2']", json!({}))
            .expect_err("a part outside the alphabet");
        assert!(
            format!("{dot:#}").contains("record id must be table:key, got heading:['doca', 'h.2']"),
            "{dot:#}"
        );
        let bare = Body::new()
            .try_delete("contains:docah-2")
            .expect_err("a dash in a bare key");
        assert!(
            format!("{bare:#}").contains("record id must be"),
            "{bare:#}"
        );
        let edge = Body::new()
            .try_insert_relation(
                "contains:['doca', 'h-2']",
                "page:doca",
                "heading:['doca', 'h-2']",
                json!({}),
            )
            .expect("a relation between array keys");
        assert!(edge
            .sql()
            .contains("RELATE page:doca->contains:['doca', 'h-2']->heading:['doca', 'h-2']"));
        let range = Body::new()
            .try_delete_range("it-em", 1, 4)
            .expect_err("a table name outside its alphabet");
        assert!(
            format!("{range:#}").contains("table name must be"),
            "{range:#}"
        );
    }

    /// The digest follows the statements and the parameters, not the order
    /// the parameters were bound in: a body read back from a log row comes
    /// in the store's order and must digest the same as the writer's.
    #[test]
    fn the_digest_is_one_bodys_whatever_the_key_order() {
        let body = Body::new().upsert("row:a", json!({ "n": 1, "v": "a" }));
        let rebound = Body::new().upsert("row:a", json!({ "v": "a", "n": 1 }));
        assert_eq!(
            body.digest(),
            rebound.digest(),
            "the order of the parameters changed the digest"
        );
        assert_eq!(
            body.digest(),
            Body::from_logged(&body.logged()).expect("logged").digest(),
            "a body read back from a log row digests differently"
        );
        assert_eq!(body.digest().len(), 16, "xxh3, 16 hex digits");
        assert_ne!(
            body.digest(),
            Body::new()
                .upsert("row:a", json!({ "n": 1, "v": "b" }))
                .digest(),
            "another parameter value has the same digest"
        );
        assert_ne!(
            body.digest(),
            Body::new()
                .upsert("row:b", json!({ "n": 1, "v": "a" }))
                .digest(),
            "another statement has the same digest"
        );
        assert_ne!(
            body.digest(),
            body.clone()
                .upsert("row:c", json!({ "n": 1, "v": "a" }))
                .digest(),
            "a longer body has the same digest"
        );
        assert_ne!(Body::new().digest(), body.digest(), "the empty body");
    }

    /// scale-audit M13: every `UPSERT` and `RELATE` the builder emits ends with
    /// `RETURN NONE`, so a guarded write's reply carries the guard's objects
    /// and not every row the body wrote (SurrealDB 2.x answers those writes
    /// with their rows; `DELETE` answers an empty array and keeps its text).
    /// A hand-written statement takes the clause when its last statement is
    /// such a write without a clause of its own; a `LET`, a `FOR` block, a
    /// `SELECT`, a `DELETE`, and a write that already has a `RETURN`,
    /// `TIMEOUT` or `PARALLEL` clause are kept as written. The builder's
    /// output passes the body rule.
    #[test]
    fn a_builder_write_ends_with_return_none() {
        let upsert = Body::new().upsert("row:a", json!({ "n": 1 }));
        assert!(upsert.sql().ends_with("RETURN NONE;"), "{}", upsert.sql());
        assert!(upsert.sql().contains("CONTENT $p0 RETURN NONE;"));
        let relate = Body::new().insert_relation("edge:1", "row:a", "row:b", json!({ "k": "v" }));
        assert!(
            relate.sql().ends_with("CONTENT $p0 RETURN NONE;"),
            "{}",
            relate.sql()
        );
        for sql in [
            "UPSERT row:c SET n = 1;",
            "INSERT INTO row [{ id: row:c, n: 1 }];",
            "LET $rows = (SELECT item FROM _layout_item:k); IF $rows != NONE { THROW \"key collision\"; }; UPSERT _layout_item:k CONTENT { item: 1 };",
        ] {
            let body = Body::new().statement(sql).expect("a write");
            assert!(
                body.sql().ends_with("RETURN NONE;"),
                "{sql} -> {}",
                body.sql()
            );
        }
        for sql in [
            "LET $x = (SELECT * FROM row:c);",
            "FOR $r IN [row:c] { DELETE type::record($r); }",
            "SELECT * FROM row:c;",
            "DELETE row:c;",
            "DELETE row:1..=4;",
            "UPSERT row:c SET n = 1 TIMEOUT 1s;",
            "DELETE row:c PARALLEL;",
        ] {
            let body = Body::new().statement(sql).expect("kept as written");
            assert!(!body.sql().contains("RETURN"), "{sql} -> {}", body.sql());
        }
        let own = Body::new()
            .statement("UPSERT row:c SET n = 1 RETURN AFTER;")
            .expect("a write with its own clause");
        assert_eq!(own.sql(), "UPSERT row:c SET n = 1 RETURN AFTER;");
        let built = upsert
            .append_body(relate)
            .delete_range("row", 1, 4)
            .delete("row:b")
            .statement("DELETE row:c;")
            .expect("delete");
        super::accept_sql(&built.sql()).expect("the builder's output passes the rule");
        assert_eq!(
            built
                .statements()
                .iter()
                .filter(|s| s.ends_with("RETURN NONE;"))
                .count(),
            2,
            "the upsert and the relation; the deletes answer nothing on 2.7.0"
        );
    }

    /// scale-audit M13: the rule's verdict, the rendered statements and the
    /// digest are built once per body, accepted or refused, and a builder
    /// method resets them.
    #[cfg(feature = "fault")]
    #[test]
    fn the_rule_and_the_digest_are_built_once_per_body() {
        let body = Body::new().upsert("row:a", json!({ "n": 1 }));
        let runs = super::accept_sql_calls();
        body.check().expect("the builder's body passes");
        body.check()
            .expect("and passes again without running the rule");
        assert_eq!(
            super::accept_sql_calls() - runs,
            1,
            "the rule ran again on the same body"
        );
        let refused = Body::from_logged(&json!({
            "statements": ["DELETE _repl:state;"],
            "params": {}
        }))
        .expect("a logged body");
        assert!(refused.check().is_err());
        assert!(refused.check().is_err());
        assert_eq!(
            super::accept_sql_calls() - runs,
            2,
            "a refused body runs the rule once too"
        );
        let sql = body.sql_text().to_string();
        let digest = body.digest_text().to_string();
        let grown = body.upsert("row:b", json!({ "n": 2 }));
        assert_ne!(grown.sql_text(), sql, "the rendered text follows the body");
        assert_ne!(grown.digest_text(), digest);
        assert!(grown.sql_text().contains("UPSERT row:b"));
        let mut bound = Body::new().upsert("row:c", json!({ "n": 1 }));
        let digest = bound.digest_text().to_string();
        bound.bind_value(json!(1));
        assert_ne!(
            bound.digest_text(),
            digest,
            "a parameter bound after the digest was taken changes it"
        );
    }

    /// review H5: a statement targeting `_repl` or `_repl_log` is refused.
    #[test]
    fn accept_sql_refuses_repl_tables() {
        for sql in [
            "DELETE _repl:state;",
            "UPDATE _repl:state SET applied_lsn = 0;",
            "UPSERT _repl_log:1 CONTENT { fence: 1 };",
            "UPSERT type::thing('_repl_log', 1) CONTENT { fence: 1 };",
            "REMOVE TABLE _repl;",
            "DEFINE TABLE _repl_log SCHEMALESS;",
        ] {
            super::accept_sql(sql).expect_err(sql);
        }
        // A value mentioning `_repl:state` after `SET` is not a table target.
        super::accept_sql("UPSERT row:1 SET note = '_repl:state';").expect("value ok");
    }

    /// review H8 / D3: `split_bytes` cuts only at document boundaries marked
    /// with `boundary()`, so one document's `DELETE` and `UPSERT` stay in the
    /// same chunk.
    #[test]
    fn split_bytes_respects_document_boundaries() {
        let mut body = Body::new();
        for i in 0..10 {
            body = body
                .delete(&format!("page:doc{i}"))
                .upsert(&format!("page:doc{i}"), json!({ "text": "x".repeat(80) }))
                .boundary();
        }
        // Small enough to force multiple chunks, and small enough that a
        // statement-level split would cut between DELETE and UPSERT.
        let pieces = body.split_bytes(220);
        assert!(
            pieces.len() > 1,
            "expected multiple chunks, got {}",
            pieces.len()
        );
        let mut seen = 0;
        for piece in &pieces {
            let sql = piece.sql();
            for i in 0..10 {
                let del = format!("DELETE page:doc{i};");
                let ups = format!("UPSERT page:doc{i} ");
                assert_eq!(
                    sql.contains(&del),
                    sql.contains(&ups),
                    "document doc{i} was split across chunks:\n{sql}"
                );
                if sql.contains(&del) {
                    seen += 1;
                }
            }
        }
        assert_eq!(seen, 10);
    }

    /// review H5: reserved layout tables and non-DDL `define` bodies are refused.
    #[test]
    fn reserved_tables_and_define_head_rule() {
        for sql in [
            "DELETE _layout:cursor;",
            "UPSERT _layout_item:1 CONTENT {};",
            "DELETE _layout_commit:1;",
            "UPDATE _layout_rids:1 SET rids = [];",
            "DEFINE TABLE _layout SCHEMALESS;",
        ] {
            super::reject_reserved_tables(sql).expect_err(sql);
        }
        super::accept_define_sql("DEFINE TABLE doc SCHEMAFULL; REMOVE FIELD old ON doc;")
            .expect("valid DDL");
        super::accept_define_sql("DEFINE TABLE doc SCHEMAFULL; DELETE doc:1;")
            .expect_err("non-DDL statement in define body");
        super::accept_define_sql("REMOVE TABLE _repl;").expect_err("reserved table in define");
        super::accept_define_sql("REMOVE TABLE _layout_item;")
            .expect_err("reserved layout table in define");
    }

    /// review H15: split_bytes scales linearly with statement count and keeps
    /// every piece within max_bytes.
    #[test]
    fn split_bytes_is_linear_and_preserves_all_statements() {
        let mut body = Body::new();
        let pad = "a".repeat(200);
        for i in 0..2000 {
            body = body.upsert(&format!("row:{i}"), json!({"i": i, "pad": pad}));
        }
        let max_bytes = 64 * 1024_u32;
        let t0 = std::time::Instant::now();
        let pieces = body.split_bytes(max_bytes);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "split_bytes on 2000 statements took {elapsed:?}"
        );
        assert!(pieces.len() > 1);
        let total_stmts: usize = pieces.iter().map(|p| p.statements.len()).sum();
        assert_eq!(total_stmts, 2000);
        for piece in &pieces {
            assert!(
                piece.byte_len() <= max_bytes,
                "piece byte_len {} > {max_bytes}",
                piece.byte_len()
            );
            assert_eq!(piece.params().len(), piece.statements.len());
        }
    }
}

//! One transaction: the fence check, the body, the log row, the position.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use crate::body::Body;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub lsn: i64,
    pub prev: i64,
    pub prev_fence: i64,
    pub fence: i64,
    pub tag: String,
    pub at: String,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReply {
    pub status: ApplyStatus,
    pub applied_lsn: i64,
    pub applied_fence: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyStatus {
    Ok,
    Already,
    Fenced,
    Gap { at: i64 },
    Divergent,
}

/// SurrealQL for one guarded write. The body is spliced as its own statements.
/// Two fences: `$wfence` (the sending writer's) is checked against `_repl:state.fence`;
/// `$fence` (the entry's own) goes on the log row and into `applied_fence`. A live
/// write sends them equal. Catch-up after a takeover keeps the entry's fence.
///
/// The log row stores `$digest`, the writer's digest of the body. `already` is
/// answered only when the row at that lsn carries the same digest: a second
/// body at the same `(lsn, fence)` is `divergent`. A row written before the
/// field existed reads `NONE`, and one an earlier release upserted since the
/// field exists reads the field's default `''` (checked on the compose image's
/// SurrealDB): either way there is nothing to compare, and it is not a
/// mismatch. A body's digest is never empty. The first resend after this
/// release must not fail a healthy copy for a row an earlier release wrote;
/// every row this release writes is compared.
pub fn script(namespace: &str, database: &str, entry: &Entry) -> String {
    let ns = quote_ident(namespace);
    let db = quote_ident(database);
    let body = entry.body.sql();
    format!(
        r#"
USE NS {ns} DB {db};
BEGIN TRANSACTION;
LET $row = (SELECT * FROM ONLY _repl:state);
LET $sf = $row.fence ?? 0;
LET $sl = $row.applied_lsn ?? 0;
LET $saf = $row.applied_fence ?? 0;
IF $sf > $wfence {{
    THROW "fenced";
}};
IF $sl = $lsn AND $saf = $fence {{
    LET $logged = (SELECT VALUE digest FROM ONLY type::thing("_repl_log", $lsn));
    IF $logged != NONE AND $logged != "" AND $logged != $digest {{
        THROW "divergent";
    }};
    UPDATE _repl:state SET fence = $wfence;
    RETURN {{ status: "already", applied_lsn: $sl, applied_fence: $saf }};
}};
IF $sl < $prev {{
    THROW string::concat("gap at ", <string> $sl);
}};
IF $sl > $prev OR $saf != $prev_fence {{
    THROW "divergent";
}};
{body}
UPSERT type::thing("_repl_log", $lsn) CONTENT {{
    fence: $fence,
    tag: $tag,
    body: $logbody,
    digest: $digest,
    at: <datetime> $at
}};
UPDATE _repl:state SET fence = $wfence, applied_lsn = $lsn, applied_fence = $fence;
RETURN {{ status: "ok", applied_lsn: $lsn, applied_fence: $fence }};
COMMIT TRANSACTION;
"#
    )
}

pub fn classify(err: &str) -> Option<ApplyStatus> {
    if err.contains("fenced") {
        return Some(ApplyStatus::Fenced);
    }
    if let Some(rest) = err.split("gap at ").nth(1) {
        let num: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        if let Ok(at) = num.parse() {
            return Some(ApplyStatus::Gap { at });
        }
    }
    if err.contains("divergent") {
        return Some(ApplyStatus::Divergent);
    }
    None
}

pub(crate) fn quote_ident(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
    {
        name.to_string()
    } else {
        format!("⟨{name}⟩")
    }
}

#[cfg(test)]
mod tests {
    use super::{script, Entry};
    use crate::body::Body;
    use serde_json::json;

    /// The log row stores the writer's digest of the body, and `already` is
    /// answered only when the row at that lsn carries the same digest. A
    /// second body at the same `(lsn, fence)` is `divergent`; a row an earlier
    /// release wrote reads `NONE` (before the field existed) or the field's
    /// default `''` (upserted since), neither of which is compared. The
    /// `already` path raises the stored fence like the `ok` path does.
    #[test]
    fn already_compares_the_digest_of_the_logged_body() {
        let entry = Entry {
            lsn: 4,
            prev: 3,
            prev_fence: 7,
            fence: 7,
            tag: "t".into(),
            at: "2026-12-06T00:00:00Z".into(),
            body: Body::new().upsert("row:1", json!({ "n": 1 })),
        };
        let text = script("ns", "db", &entry);
        assert!(
            text.contains("digest: $digest"),
            "the log row must store the digest the writer bound"
        );
        let already = text
            .split("IF $sl = $lsn AND $saf = $fence {\n")
            .nth(1)
            .expect("already branch")
            .split("\n};")
            .next()
            .unwrap()
            .to_string();
        let lookup = already
            .find("SELECT VALUE digest FROM ONLY")
            .expect("the stored digest is read");
        let compare = already
            .find("IF $logged != NONE AND $logged != \"\" AND $logged != $digest {")
            .expect("the stored digest is compared, unless the row has none");
        let refuse = already
            .find(r#"THROW "divergent";"#)
            .expect("a mismatch is divergent");
        let raise = already
            .find("UPDATE _repl:state SET fence = $wfence;")
            .expect("the already path raises the fence");
        let reply = already
            .find(r#"RETURN { status: "already""#)
            .expect("already reply");
        assert!(
            lookup < compare && compare < refuse && refuse < raise && raise < reply,
            "{already}"
        );
    }
}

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
/// Statement index of the first body statement in [`script`]'s response:
/// `USE` (0), 4 `LET`s (1..=4), 4 `IF`s (5..=8). Only errors raised at an
/// index strictly below this came from the guard itself; anything at or after
/// it is a body error (review M5).
pub(crate) const FIRST_BODY_STATEMENT: usize = 9;

/// The variables [`script`] binds itself. A body parameter with one of these
/// names is refused: bound after the guard's, it would overwrite it.
const BOUND_BY_THE_GUARD: &[&str] = &[
    "lsn",
    "prev",
    "prev_fence",
    "fence",
    "wfence",
    "tag",
    "at",
    "logstmts",
    "digest",
];

/// SurrealQL for one guarded write. The body is spliced as its own statements.
/// Two fences: `$wfence` (the sending writer's) is checked against `_repl:state.fence`;
/// `$fence` (the entry's own) goes on the log row and into `applied_fence`. A live
/// write sends them equal. Catch-up after a takeover keeps the entry's fence.
///
/// The log row's `body` is `$logstmts` (the statements) and a `params` object
/// the server builds from the parameters the body's own statements already
/// bind, so the request carries each parameter once, not once for the body
/// and once more for the log row (scale-audit M13). Every write of the script
/// ends with `RETURN NONE`, like every write the builder emits: SurrealDB 2.x
/// answers a write with the row it wrote when it runs outside a transaction
/// (a refill's or a replay's body does, through `run_body`). Inside this
/// transaction 2.7.0 reports the transaction's value alone, two results for
/// the whole script whatever the body.
pub fn script(namespace: &str, database: &str, entry: &Entry) -> anyhow::Result<String> {
    let ns = quote_ident(namespace)?;
    let db = quote_ident(database)?;
    let body = entry.body.sql_text();
    // Each name is spliced into the script, so it may only be an identifier,
    // and a body parameter is bound after the guard's own, so it may not be
    // one of theirs (a logged body with such a name would overwrite the
    // guard's `$lsn`, say): either is refused here, before anything runs.
    // The builder names parameters `p<n>`.
    let mut params = String::new();
    for key in entry.body.params().keys() {
        let identifier = !key.is_empty()
            && !key.starts_with(|c: char| c.is_ascii_digit())
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !identifier {
            anyhow::bail!("body parameter {key:?} is not an identifier");
        }
        if BOUND_BY_THE_GUARD.contains(&key.as_str()) {
            anyhow::bail!("body parameter {key:?} is bound by the guard");
        }
        if !params.is_empty() {
            params.push_str(", ");
        }
        params.push_str(key);
        params.push_str(": $");
        params.push_str(key);
    }
    Ok(format!(
        r#"
USE NS {ns} DB {db};
BEGIN TRANSACTION;
LET $row = (SELECT * FROM ONLY _repl:state);
LET $sf = $row.fence ?? 0;
LET $sl = $row.applied_lsn ?? 0;
LET $saf = $row.applied_fence ?? 0;
IF $sf > $wfence {{
    THROW "__repl_fenced__";
}};
IF $sl = $lsn AND $saf = $fence {{
    LET $logged = (SELECT VALUE digest FROM ONLY type::thing("_repl_log", $lsn));
    IF $logged != NONE AND $logged != "" AND $logged != $digest {{
        THROW "__repl_divergent__";
    }};
    UPDATE _repl:state SET fence = $wfence;
    RETURN {{ status: "already", applied_lsn: $sl, applied_fence: $saf }};
}};
IF $sl < $prev {{
    THROW string::concat("__repl_gap__ ", <string> $sl);
}};
IF $sl > $prev OR $saf != $prev_fence {{
    THROW "__repl_divergent__";
}};
{body}
UPSERT type::thing("_repl_log", $lsn) CONTENT {{
    fence: $fence,
    tag: $tag,
    body: {{ statements: $logstmts, params: {{ {params} }} }},
    digest: $digest,
    at: <datetime> $at
}} RETURN NONE;
UPDATE _repl:state SET fence = $wfence, applied_lsn = $lsn, applied_fence = $fence RETURN NONE;
RETURN {{ status: "ok", applied_lsn: $lsn, applied_fence: $fence }};
COMMIT TRANSACTION;
"#
    ))
}

/// Classify a guard `THROW` message. Matches the whole message (after
/// stripping SurrealDB's `"An error occurred:"` prefix). Accepts the
/// `__repl_*__` markers and, for one release during rolling upgrades, the
/// legacy exact words (`fenced`, `divergent`, `gap at N`).
pub fn classify(err: &str) -> Option<ApplyStatus> {
    let msg = err.trim();
    let msg = msg
        .strip_prefix("An error occurred:")
        .map(str::trim)
        .unwrap_or(msg);
    if msg == "__repl_fenced__" || msg == "fenced" {
        return Some(ApplyStatus::Fenced);
    }
    if msg == "__repl_divergent__" || msg == "divergent" {
        return Some(ApplyStatus::Divergent);
    }
    if let Some(rest) = msg
        .strip_prefix("__repl_gap__ ")
        .or_else(|| msg.strip_prefix("gap at "))
    {
        if let Ok(at) = rest.parse::<i64>() {
            return Some(ApplyStatus::Gap { at });
        }
    }
    None
}

/// Quote a SurrealQL identifier, failing closed on empty names, angle-bracket
/// delimiters (`⟨`, `⟩`), and any control character (`\r`, `\n`, `\0`, etc.).
pub(crate) fn quote_ident(name: &str) -> anyhow::Result<String> {
    if name.is_empty() {
        anyhow::bail!("empty SurrealQL identifier");
    }
    if let Some(bad) = name
        .chars()
        .find(|c| *c == '⟨' || *c == '⟩' || c.is_control())
    {
        anyhow::bail!("invalid SurrealQL identifier {name:?}: disallowed character {bad:?}");
    }
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
    {
        Ok(name.to_string())
    } else {
        Ok(format!("⟨{name}⟩"))
    }
}

#[cfg(test)]
mod tests {
    use super::{quote_ident, script, Entry};
    use crate::body::Body;
    use serde_json::json;

    #[test]
    fn quote_ident_refuses_delimiters_and_control_chars() {
        assert_eq!(quote_ident("search").unwrap(), "search");
        assert_eq!(quote_ident("_repl").unwrap(), "_repl");
        assert_eq!(
            quote_ident("77e4a2b1-8b40-5979-a73c-fd4477216d00").unwrap(),
            "⟨77e4a2b1-8b40-5979-a73c-fd4477216d00⟩"
        );
        for bad in [
            "",
            "search⟩; USE DB x; REMOVE TABLE victim; USE NS ⟨search",
            "a⟨b",
            "a⟩b",
            "a\rb",
            "a\nb",
            "a\0b",
            "a\tb",
            "a\x7fb",
        ] {
            assert!(
                quote_ident(bad).is_err(),
                "quote_ident({bad:?}) must be refused"
            );
        }
        let entry = Entry {
            lsn: 1,
            prev: 0,
            prev_fence: 0,
            fence: 1,
            tag: "t".into(),
            at: "2026-12-14T00:00:00Z".into(),
            body: Body::new().upsert("row:1", json!({ "n": 1 })),
        };
        assert!(script(
            "search⟩; USE DB x; REMOVE TABLE victim; USE NS ⟨search",
            "db",
            &entry
        )
        .is_err());
        assert!(script("search", "a⟩; REMOVE DATABASE ⟨b", &entry).is_err());
    }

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
        let text = script("ns", "db", &entry).expect("script");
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
            .find(r#"THROW "__repl_divergent__";"#)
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

    /// scale-audit M13: the log row's `body` is built on the server from the
    /// parameters the body's statements already bind, so the request carries
    /// each parameter once; the guard's own writes end with `RETURN NONE`,
    /// like the body's. A parameter name that is not an identifier, or one
    /// the guard binds itself, is refused before anything runs.
    #[test]
    fn the_log_row_body_is_derived_on_the_server() {
        let entry = |body| Entry {
            lsn: 1,
            prev: 0,
            prev_fence: 0,
            fence: 1,
            tag: "t".into(),
            at: "2026-12-19T00:00:00Z".into(),
            body,
        };
        let text = script(
            "ns",
            "db",
            &entry(
                Body::new()
                    .upsert("row:1", json!({ "n": 1 }))
                    .upsert("row:2", json!({ "n": 2 })),
            ),
        )
        .expect("script");
        assert!(
            text.contains("body: { statements: $logstmts, params: { p0: $p0, p1: $p1 } }"),
            "{text}"
        );
        assert!(
            !text.contains("logbody"),
            "the parameters are not bound a second time for the log row"
        );
        assert!(
            text.contains(
                "at: <datetime> $at\n} RETURN NONE;\nUPDATE _repl:state SET fence = $wfence, applied_lsn = $lsn, applied_fence = $fence RETURN NONE;"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "\nUPSERT row:1 CONTENT $p0 RETURN NONE;\nUPSERT row:2 CONTENT $p1 RETURN NONE;\n"
            ),
            "{text}"
        );
        let text = script("ns", "db", &entry(Body::new())).expect("the hole's script");
        assert!(
            text.contains("body: { statements: $logstmts, params: {  } }"),
            "{text}"
        );
        for name in ["not an identifier", "1abc", "", "lsn", "digest", "logstmts"] {
            let body = Body::from_logged(&json!({
                "statements": ["UPSERT row:1 CONTENT $x;"],
                "params": { name: 1 }
            }))
            .expect("a logged body");
            assert!(
                script("ns", "db", &entry(body)).is_err(),
                "{name:?} was spliced in"
            );
        }
    }

    #[test]
    fn classify_rejects_substrings_in_arbitrary_errors() {
        use super::classify;
        assert_eq!(
            classify("Found 'fenced' for field `level`, with record `doc:1`, but expected a int"),
            None
        );
        assert_eq!(
            classify(
                "Found 'divergent' for field `level`, with record `doc:1`, but expected a int"
            ),
            None
        );
        assert_eq!(
            classify("Found 'gap at 5' for field `level`, with record `doc:1`, but expected a int"),
            None
        );
        assert_eq!(
            classify("Found '__repl_fenced__' for field `level`, with record `doc:1`, but expected a int"),
            None
        );
        assert_eq!(classify("An error occurred: __repl_gap__ 5 trailing"), None);
    }

    #[test]
    fn classify_matches_whole_markers_and_legacy_fallback() {
        use super::{classify, ApplyStatus};
        assert_eq!(classify("__repl_fenced__"), Some(ApplyStatus::Fenced));
        assert_eq!(
            classify("An error occurred: __repl_fenced__"),
            Some(ApplyStatus::Fenced)
        );
        assert_eq!(classify("__repl_divergent__"), Some(ApplyStatus::Divergent));
        assert_eq!(
            classify("An error occurred: __repl_divergent__"),
            Some(ApplyStatus::Divergent)
        );
        assert_eq!(classify("__repl_gap__ 5"), Some(ApplyStatus::Gap { at: 5 }));
        assert_eq!(
            classify("An error occurred: __repl_gap__ 0"),
            Some(ApplyStatus::Gap { at: 0 })
        );
        // Rolling-upgrade fallback: old words matched whole only.
        assert_eq!(classify("fenced"), Some(ApplyStatus::Fenced));
        assert_eq!(
            classify("An error occurred: fenced"),
            Some(ApplyStatus::Fenced)
        );
        assert_eq!(classify("divergent"), Some(ApplyStatus::Divergent));
        assert_eq!(classify("gap at 5"), Some(ApplyStatus::Gap { at: 5 }));
        assert_eq!(
            classify("An error occurred: gap at 5"),
            Some(ApplyStatus::Gap { at: 5 })
        );
    }
}

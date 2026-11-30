//! Step 6. The same three workloads on the segment journal and on `_repl_log`
//! in RocksDB, on search node :28731. Fault injection is off.
//!
//! `cargo run -p surrealastic --release --bin journal_bench`
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use surrealastic::journal::{Journal, Record, SEGMENT_BYTES, SEGMENT_ENTRIES};
use surrealdb::engine::remote::ws::{Client, Ws};
use surrealdb::opt::auth::Root;
use surrealdb::opt::Config as SdConfig;
use surrealdb::Surreal;

const URL: &str = "127.0.0.1:28731";
const NS: &str = "bench";
const DB_WRITE: &str = "journal_write";
const DB_CATCHUP: &str = "journal_catchup";
const DB_PRUNE: &str = "journal_prune";
const SMALL: i64 = 10_000;
const LARGE: i64 = 200;
const LARGE_BYTES: usize = 4 * 1024 * 1024;
const CATCHUP: i64 = 1_200;
const PRUNE: i64 = 100_000;
const TAIL: i64 = 10;
const BATCH: i64 = 500;

struct Sample {
    ms: u128,
    disk: u64,
    bytes: u64,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/journal-bench");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    let db = dial().await?;
    let result = workloads(&root, &db).await;
    let _ = std::fs::remove_dir_all(&root);
    for database in [DB_WRITE, DB_CATCHUP, DB_PRUNE, "journal_catchup_copy"] {
        let _ = remove_db(&db, database).await;
    }
    result
}

async fn workloads(root: &std::path::Path, db: &Surreal<Client>) -> anyhow::Result<()> {
    let disk = rocks_bytes()?;
    eprintln!("search.db is {disk} bytes");
    ensure(db, DB_WRITE).await?;
    ensure(db, DB_CATCHUP).await?;
    ensure(db, DB_PRUNE).await?;

    eprintln!("probe one {LARGE_BYTES}-byte log row");
    put_log(db, DB_WRITE, 1, &large_body()).await?;
    exec(
        db,
        &format!("USE NS {NS} DB {DB_WRITE}; DELETE _repl_log:1;"),
    )
    .await?;

    eprintln!("write: {SMALL} small + {LARGE} x {LARGE_BYTES} bytes");
    let segment_write = segment_write(&root.join("write")).await?;
    let rocks_before = rocks_bytes()?;
    let rocks_write = rocks_write(db).await?;
    let rocks_after = rocks_bytes()?;
    let rocks_write = Sample {
        disk: rocks_after.saturating_sub(rocks_before),
        ..rocks_write
    };
    remove_db(db, DB_WRITE).await?;

    eprintln!("catch-up: {CATCHUP} entries");
    let segment_catch = segment_catchup(&root.join("catchup"))?;
    let rocks_catch = rocks_catchup(db).await?;
    remove_db(db, DB_CATCHUP).await?;

    eprintln!("prune: {PRUNE} entries, leave a tail of {TAIL}");
    let segment_prune = segment_prune(&root.join("prune"))?;
    let rocks_before = rocks_bytes()?;
    let rocks_prune = rocks_prune(db).await?;
    let rocks_after = rocks_bytes()?;
    let rocks_prune = Sample {
        disk: rocks_after.saturating_sub(rocks_before),
        ..rocks_prune
    };
    remove_db(db, DB_PRUNE).await?;

    println!("write");
    print_pair("segment", &segment_write);
    print_pair("rocks", &rocks_write);
    println!("catchup");
    print_pair("segment", &segment_catch);
    print_pair("rocks", &rocks_catch);
    println!("prune");
    print_pair("segment", &segment_prune);
    print_pair("rocks", &rocks_prune);
    Ok(())
}

fn print_pair(name: &str, sample: &Sample) {
    println!(
        "{name} ms={} disk={} bytes={}",
        sample.ms, sample.disk, sample.bytes
    );
}

async fn dial() -> anyhow::Result<Surreal<Client>> {
    let sd = SdConfig::new().query_timeout(Duration::from_secs(600));
    let db = Surreal::new::<Ws>((URL, sd)).await.context("dial :28731")?;
    db.signin(Root {
        username: "venus",
        password: "venus",
    })
    .await
    .context("signin")?;
    Ok(db)
}

async fn ensure(db: &Surreal<Client>, database: &str) -> anyhow::Result<()> {
    exec(
        db,
        &format!(
            "DEFINE NAMESPACE IF NOT EXISTS {NS}; USE NS {NS}; DEFINE DATABASE IF NOT EXISTS {database}; USE NS {NS} DB {database}; DEFINE TABLE IF NOT EXISTS _repl_log SCHEMALESS;"
        ),
    )
    .await
}

async fn remove_db(db: &Surreal<Client>, database: &str) -> anyhow::Result<()> {
    exec(
        db,
        &format!("USE NS {NS}; REMOVE DATABASE IF EXISTS {database};"),
    )
    .await
}

async fn exec(db: &Surreal<Client>, sql: &str) -> anyhow::Result<()> {
    db.query(sql)
        .await
        .with_context(|| format!("query {sql}"))?
        .check()
        .with_context(|| format!("check {sql}"))?;
    Ok(())
}

fn small_body(n: i64) -> Vec<u8> {
    format!("{{\"n\":{n}}}").into_bytes()
}

fn large_body() -> Vec<u8> {
    vec![b'x'; LARGE_BYTES]
}

fn rec(lsn: i64, body: &[u8]) -> Record {
    Record {
        lsn,
        fence: 1,
        tag: "bench".into(),
        body: body.to_vec(),
    }
}

async fn segment_write(dir: &std::path::Path) -> anyhow::Result<Sample> {
    let mut journal = Journal::open(dir, SEGMENT_ENTRIES, SEGMENT_BYTES)?;
    let started = Instant::now();
    for lsn in 1..=SMALL {
        journal.append(&rec(lsn, &small_body(lsn)))?;
        if lsn % 1000 == 0 {
            eprintln!("  segment small {lsn}");
        }
    }
    let heavy = large_body();
    for n in 1..=LARGE {
        journal.append(&rec(SMALL + n, &heavy))?;
        if n % 20 == 0 {
            eprintln!("  segment large {n}");
        }
    }
    Ok(Sample {
        ms: started.elapsed().as_millis(),
        disk: journal.on_disk(),
        bytes: journal.bytes_written(),
    })
}

async fn rocks_write(db: &Surreal<Client>) -> anyhow::Result<Sample> {
    let started = Instant::now();
    let mut bytes = 0_u64;
    for lsn in 1..=SMALL {
        bytes += put_log(db, DB_WRITE, lsn, &small_body(lsn)).await?;
        if lsn % 1000 == 0 {
            eprintln!("  rocks small {lsn}");
        }
    }
    let heavy = large_body();
    for n in 1..=LARGE {
        bytes += put_log(db, DB_WRITE, SMALL + n, &heavy).await?;
        if n % 20 == 0 {
            eprintln!("  rocks large {n}");
        }
    }
    Ok(Sample {
        ms: started.elapsed().as_millis(),
        disk: 0,
        bytes,
    })
}

async fn put_log(
    db: &Surreal<Client>,
    database: &str,
    lsn: i64,
    body: &[u8],
) -> anyhow::Result<u64> {
    let sql = format!(
        "USE NS {NS} DB {database}; UPSERT _repl_log:{lsn} CONTENT {{ fence: 1, tag: 'bench', body: {{ statements: ['UPSERT item:1 CONTENT $payload;'], params: {{ payload: $payload }} }}, at: time::now() }};"
    );
    let sent = sql.len() as u64 + body.len() as u64;
    db.query(sql)
        .bind(("payload", String::from_utf8_lossy(body).into_owned()))
        .await
        .with_context(|| format!("upsert {lsn}"))?
        .check()
        .with_context(|| format!("upsert {lsn}"))?;
    Ok(sent)
}

fn segment_catchup(dir: &std::path::Path) -> anyhow::Result<Sample> {
    let mut source = Journal::open(&dir.join("source"), SEGMENT_ENTRIES, SEGMENT_BYTES)?;
    for lsn in 1..=CATCHUP {
        source.append(&rec(lsn, &small_body(lsn)))?;
    }
    let mut target = Journal::open(&dir.join("target"), SEGMENT_ENTRIES, SEGMENT_BYTES)?;
    let started = Instant::now();
    let mut from = 1;
    while from <= CATCHUP {
        let to = from.saturating_add(BATCH - 1).min(CATCHUP);
        let rows = source.read_range(from, to)?;
        if rows.len() as i64 != to - from + 1 {
            bail!(
                "segment catch-up read {from}..={to} returned {}",
                rows.len()
            );
        }
        for row in &rows {
            target.append(row)?;
        }
        from = to + 1;
    }
    if target.tip() != CATCHUP {
        bail!("segment target tip {}", target.tip());
    }
    Ok(Sample {
        ms: started.elapsed().as_millis(),
        disk: source.on_disk(),
        bytes: source.bytes_read(),
    })
}

async fn rocks_catchup(db: &Surreal<Client>) -> anyhow::Result<Sample> {
    for lsn in 1..=CATCHUP {
        put_log(db, DB_CATCHUP, lsn, &small_body(lsn)).await?;
    }
    ensure(db, "journal_catchup_copy").await?;
    let started = Instant::now();
    let mut bytes = 0_u64;
    let mut from = 1;
    let mut applied = 0;
    while from <= CATCHUP {
        let to = from.saturating_add(BATCH - 1).min(CATCHUP);
        let sql = format!("USE NS {NS} DB {DB_CATCHUP}; SELECT * FROM _repl_log:{from}..={to};");
        let mut response = db
            .query(&sql)
            .await
            .with_context(|| format!("read {from}..={to}"))?
            .check()
            .context("read check")?;
        bytes += response_len(&mut response) as u64;
        for lsn in from..=to {
            put_log(db, "journal_catchup_copy", lsn, &small_body(lsn)).await?;
            applied = lsn;
        }
        from = to + 1;
    }
    remove_db(db, "journal_catchup_copy").await?;
    if applied != CATCHUP {
        bail!("rocks target applied {applied}");
    }
    Ok(Sample {
        ms: started.elapsed().as_millis(),
        disk: 0,
        bytes,
    })
}

fn segment_prune(dir: &std::path::Path) -> anyhow::Result<Sample> {
    let mut journal = Journal::open(dir, SEGMENT_ENTRIES, SEGMENT_BYTES)?;
    let total = PRUNE + TAIL;
    for lsn in 1..=total {
        journal.append(&rec(lsn, &small_body(lsn)))?;
        if lsn % 10_000 == 0 {
            eprintln!("  segment fill {lsn}");
        }
    }
    let started = Instant::now();
    let dropped = journal.prune(PRUNE)?;
    let ms = started.elapsed().as_millis();
    if journal.oldest() != Some(PRUNE + 1) {
        bail!("oldest after prune is {:?}", journal.oldest());
    }
    let rows = journal.read_range(PRUNE + 1, total)?;
    if rows.len() as i64 != TAIL {
        bail!("tail after prune is {}", rows.len());
    }
    let files = journal.files()?;
    if files.iter().any(|name| !name.ends_with(".seg")) {
        bail!("tombstone left after prune: {files:?}");
    }
    eprintln!("  segment dropped {dropped} files");
    Ok(Sample {
        ms,
        disk: journal.on_disk(),
        bytes: journal.bytes_written(),
    })
}

async fn rocks_prune(db: &Surreal<Client>) -> anyhow::Result<Sample> {
    let total = PRUNE + TAIL;
    let mut bytes = 0_u64;
    let mut batch = String::new();
    let mut pending = 0;
    for lsn in 1..=total {
        let body = small_body(lsn);
        bytes += body.len() as u64;
        batch.push_str(&format!(
            "UPSERT _repl_log:{lsn} CONTENT {{ fence: 1, tag: 'bench', body: {{ n: {lsn} }}, at: time::now() }};"
        ));
        pending += 1;
        if pending == 200 || lsn == total {
            exec(db, &format!("USE NS {NS} DB {DB_PRUNE}; {batch}")).await?;
            batch.clear();
            pending = 0;
            if lsn % 10_000 == 0 || lsn == total {
                eprintln!("  rocks fill {lsn}");
            }
        }
    }
    let started = Instant::now();
    exec(
        db,
        &format!("USE NS {NS} DB {DB_PRUNE}; DELETE _repl_log:..={PRUNE};"),
    )
    .await?;
    let ms = started.elapsed().as_millis();
    let sql = format!(
        "USE NS {NS} DB {DB_PRUNE}; SELECT VALUE id FROM _repl_log:{0}..={total};",
        PRUNE + 1
    );
    let mut response = db
        .query(sql)
        .await
        .context("tail")?
        .check()
        .context("tail")?;
    let text = response_text(&mut response);
    let left = text.matches("_repl_log:").count() as i64;
    if left != TAIL {
        bail!("rocks tail after prune is {left}: {text}");
    }
    Ok(Sample { ms, disk: 0, bytes })
}

fn response_text(response: &mut surrealdb::Response) -> String {
    let mut text = String::new();
    for index in 0..16 {
        let Ok(value) = response.take::<surrealdb::Value>(index) else {
            continue;
        };
        text.push_str(&value.to_string());
    }
    text
}

fn response_len(response: &mut surrealdb::Response) -> usize {
    response_text(response).len()
}

fn rocks_bytes() -> anyhow::Result<u64> {
    let out = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-v",
            "venus_surreal-search-0-data:/data:ro",
            "alpine:3",
            "du",
            "-sb",
            "/data/search.db",
        ])
        .output()
        .context("measure search.db")?;
    if !out.status.success() {
        bail!(
            "du search.db: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("0")
        .parse()
        .context("du bytes")
}

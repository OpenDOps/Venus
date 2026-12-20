//! `venus-graph serve` migrates, then holds `writer:{ws}` for each workspace
//! in `VENUS_GRAPH_WORKSPACES`, and runs the monitor while it holds `monitor`. Postgres is `DATABASE_URL`.
//! Ctrl-C, and SIGTERM (a supervisor's stop), end it through one exit path that
//! gives the leases up at once; one that comes during start-up is honoured once
//! `serve` returned. `venus-graph serve: ready` is printed when its loop runs.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::env;

use anyhow::Context;
use surrealastic::Config;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = env::args().skip(1);
    if args.next().as_deref() != Some("serve") {
        anyhow::bail!("usage: venus-graph serve");
    }
    let database_url = env::var("DATABASE_URL").context("DATABASE_URL is unset")?;
    let workspaces =
        env::var("VENUS_GRAPH_WORKSPACES").context("VENUS_GRAPH_WORKSPACES is unset")?;
    // Each a hyphenated UUID: the claim loop below reads `graph_jobs`, whose
    // `workspace_id` is a UUID column (scale-audit L4).
    let list = venus_graph::served_workspaces(&workspaces)?;
    let holder = venus_graph::holder_name(
        env::var("VENUS_GRAPH_HOLDER").ok().as_deref(),
        env::var("HOSTNAME").ok().as_deref(),
    );
    // What ends `serve`: Ctrl-C, and on unix SIGTERM, which a supervisor
    // sends to stop the process (scale-audit L3). Made once, before `serve`:
    // the monitor lease and a writer lease are taken inside `serve`, and a
    // stop that comes during start-up must meet a listener, or the signal
    // kills the process and the leases stay for the rest of `REPL_LEASE_MS`.
    // It is kept until the loop's first wait, and ends `serve` through the
    // same exit path as a later one. Both `Signal`s are made here, not on a
    // first poll (`ctrl_c()` would register only then).
    #[cfg(unix)]
    let mut stopped = {
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                .context("listen for SIGINT")?;
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .context("listen for SIGTERM")?;
        Box::pin(async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
        })
    };
    #[cfg(not(unix))]
    let mut stopped = Box::pin(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    let mut served =
        venus_graph::serve(&database_url, &list, &holder, Config::try_from_env()?).await?;
    // A process that holds no writer lease still routes reads and can take
    // the monitor lease over (step 11), so it keeps running.
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .context("graph_jobs postgres")?;
    // Said once the loop runs: until then a lease may already be held, so
    // "it holds the lease" does not mean "it listens for a stop".
    let held = served
        .layouts
        .iter()
        .filter(|layout| layout.is_some())
        .count();
    eprintln!(
        "venus-graph serve: ready: {held} of {} writer lease(s) held",
        list.len()
    );
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                served.reconcile_layouts().await;
                for (ws, layout) in list.iter().zip(served.layouts.iter()) {
                    if layout.is_none() {
                        continue;
                    }
                    // This loop has no documents to project: it records the
                    // sha of a row that names no doc, and leaves a row that
                    // names docs pending for a holder that projects them
                    // (scale-audit M22).
                    match venus_graph::claim_sha_job(&pool, ws, &holder).await {
                        Ok(Some(job)) => match venus_graph::record_sha(&pool, &job, &holder).await {
                            Ok(sha) => eprintln!("graph_jobs {ws} {sha}"),
                            Err(err) => eprintln!("graph_jobs record {ws}: {err:#}"),
                        },
                        Ok(None) => {}
                        Err(err) => eprintln!("graph_jobs claim {ws}: {err:#}"),
                    }
                }
            }
        }
    }
    // Not by dropping `served`: `Layout::drop` and `Monitor::drop` stop the
    // tasks and leave `repl_lease` as a process that died does, so a stand-by
    // would wait one lease (`REPL_LEASE_MS`) for each (scale-audit L3).
    served.shutdown().await;
    Ok(())
}

//! `venus-graph serve` migrates, then holds `writer:{ws}` for each workspace
//! in `VENUS_GRAPH_WORKSPACES`, and runs the monitor while it holds `monitor`. Postgres is `DATABASE_URL`.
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
    let mut served =
        venus_graph::serve(&database_url, &list, &holder, Config::try_from_env()?).await?;
    // A process that holds no writer lease still routes reads and can take
    // the monitor lease over (step 11), so it keeps running.
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .context("graph_jobs postgres")?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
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
    Ok(())
}

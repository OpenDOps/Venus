//! What the live suites (`recover`, `live`, `layout_live`) share: the compose
//! `up` a world init runs.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const ATTEMPTS: u32 = 3;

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

/// A failed `docker` call's output, stderr then stdout.
fn text_of(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    )
}

/// The containers a failed `compose up --wait` named, one per line of the
/// form `container <name> is unhealthy`.
fn unhealthy_containers(text: &str) -> Vec<&str> {
    text.lines()
        .filter_map(|line| {
            let (head, _) = line.trim().split_once(" is unhealthy")?;
            let (_, name) = head.rsplit_once("container ")?;
            Some(name.trim())
        })
        .collect()
}

/// Whether `container`'s health status reads `healthy` within `bound`.
fn wait_healthy(container: &str, bound: Duration) -> bool {
    let deadline = Instant::now() + bound;
    loop {
        let out = docker(&["inspect", "--format", "{{.State.Health.Status}}", container]);
        if String::from_utf8_lossy(&out.stdout).trim() == "healthy" {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// `docker compose --profile graph up -d --wait --wait-timeout <wait_timeout> <services>`,
/// run again over a container Docker still reports `unhealthy`. The last attempt's output.
///
/// `--wait` fails at once on a service container whose health status reads
/// `unhealthy`, and that status outlives its cause: `docker pause` sets it at
/// once and `docker unpause` leaves it until the next check passes (about
/// 2.5 s). A world init runs from whichever test takes the suite's lock first,
/// which can be inside that window after another test or the slot's restore
/// released a node. So when the output names a container `is unhealthy`, each
/// is polled with `docker inspect` until it reads `healthy` (for at most
/// `wait_timeout`, the `up`'s own bound) and the `up` runs again, up to
/// [`ATTEMPTS`] times. Any other failure, and an `unhealthy` that does not
/// clear, is the last output for the caller to judge.
pub fn compose_up_wait(services: &[&str], wait_timeout: u32) -> Output {
    let timeout = wait_timeout.to_string();
    let mut args = vec![
        "compose",
        "--profile",
        "graph",
        "up",
        "-d",
        "--wait",
        "--wait-timeout",
        &timeout,
    ];
    args.extend_from_slice(services);
    let bound = Duration::from_secs(u64::from(wait_timeout));
    let mut attempt = 0;
    loop {
        attempt += 1;
        let out = docker(&args);
        if out.status.success() {
            return out;
        }
        let text = text_of(&out);
        let unhealthy = unhealthy_containers(&text);
        if attempt == ATTEMPTS || unhealthy.is_empty() {
            return out;
        }
        eprintln!(
            "compose up {}: attempt {attempt} of {ATTEMPTS} found {} unhealthy; waiting for healthy",
            services.join(" "),
            unhealthy.join(", ")
        );
        for container in &unhealthy {
            let started = Instant::now();
            if !wait_healthy(container, bound) {
                eprintln!(
                    "compose up: {container} is still not healthy after {:?}",
                    started.elapsed()
                );
            }
        }
    }
}

/// [`compose_up_wait`], panicking with the last output when the `up` did not
/// succeed; `what` names the `up` in the message.
pub fn compose_up(services: &[&str], wait_timeout: u32, what: &str) {
    let out = compose_up_wait(services, wait_timeout);
    assert!(
        out.status.success(),
        "{what}\n{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
}

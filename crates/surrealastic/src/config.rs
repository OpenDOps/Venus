//! Every default in scale.md, read from an environment variable of that name.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::env;
use std::time::Duration;

/// Lease length and renew interval have no scale.md identifier.
/// Tests override them here. The named defaults below use their scale.md names.
#[derive(Debug, Clone)]
pub struct Config {
    pub lease: Duration,
    pub renew: Duration,
    pub entry_docs: u32,
    pub entry_bytes: u32,
    pub lag_entries: u64,
    pub lag: Duration,
    pub catchup_batch: u32,
    pub log_retain: Duration,
    pub log_retain_entries: u64,
    /// `REPL_LOG_ALERT`: a set whose log holds more entries than this logs an
    /// alert on its retention schedule (review L2). Graph logs are kept whole
    /// until step 14 archives them, so this is how an operator learns. `0`: off.
    pub log_alert: u64,
    /// `REPL_LOG_ALERT_BYTES`: a set whose `_repl_log` (plus `_layout_commit`
    /// on a commit set) holds more bytes than this logs an alert on its
    /// retention schedule (review H14). `0`: off.
    pub log_alert_bytes: u64,
    /// `REPL_VERIFY_MS`: how often the layout's probe compares rows between a
    /// set's copies (review L3). `0`: never.
    pub verify: Duration,
    /// Claim, a catch-up that reaches the head, and every `REPL_CATCHUP_BATCH`
    /// writes run retention. `Writer::retain` runs either way. Recover tests
    /// that still read a fully applied log leave this off.
    pub retain_log: bool,
    /// A graph commit set is not trimmed until step 14 archives it.
    /// A scratch commit set in a test turns this on.
    pub trim_graph: bool,
    pub probe: Duration,
    /// `REPL_SWEEP_MS`: how often the writer stores each copy's position in
    /// `repl_copy.applied_lsn` (step 11). A copy written since the last sweep
    /// stores what its replies said; any other copy is read. `0`: never.
    pub sweep: Duration,
    /// How often the router reloads the map when `NOTIFY repl_map` does not fire.
    pub map_reload: Duration,
    pub down: Duration,
    pub reallocate_delay: Duration,
    /// `REPL_PLACE`: a layout keeps each set's copies on its rendezvous homes
    /// (step 12): a joining node takes copies, a node `down` past
    /// `REPL_REALLOCATE_DELAY_MS` is replaced, a draining node is emptied.
    /// Tests that place copies by hand turn it off. `0` turns it off.
    pub place: bool,
    pub max_builds_per_node: u32,
    pub hedge_floor: Duration,
    /// Second copy on a slow read. `failover` waits for an error. `hedge` sends
    /// the same read after this copy's p95.
    pub speculative: Speculative,
    pub shard_timeout: Duration,
    pub hydrate: Duration,
    pub p95_target: Duration,
    pub graph_copies: u32,
    pub archive_url: String,
    pub backup_at: String,
    pub surreal_user: String,
    pub surreal_pass: String,
    /// Namespace-scoped user for `POST /import` during snapshot rebuilds
    /// (review H5). Defined `ON NAMESPACE` with `ROLES OWNER` before import.
    pub import_user: String,
    /// Password for `import_user` (`REPL_IMPORT_PASS`). Empty falls back to
    /// `surreal_pass` so dev and test nodes need no extra env var.
    pub import_pass: String,
    /// PEM CA bundle for TLS (`wss://`) nodes (`REPL_TLS_CA`). Required for TLS
    /// nodes; empty is refused when dialing or probing TLS.
    pub tls_ca: String,
    /// `REPL_MAX_DUMP_BYTES`: maximum size of an exported snapshot dump file
    /// (review M19). Default 4 GiB.
    pub max_dump_bytes: u64,
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            lease: Duration::from_millis(env_u64("REPL_LEASE_MS", 10_000)),
            renew: Duration::from_millis(env_u64("REPL_RENEW_MS", 3_000)),
            entry_docs: env_u64("REPL_ENTRY_DOCS", 256) as u32,
            entry_bytes: env_u64("REPL_ENTRY_BYTES", 4 * 1024 * 1024) as u32,
            lag_entries: env_u64("REPL_LAG_MAX", 64),
            lag: Duration::from_millis(env_u64("REPL_LAG_MAX_MS", 1_000)),
            catchup_batch: env_u64("REPL_CATCHUP_BATCH", 500) as u32,
            log_retain: Duration::from_secs(env_u64("REPL_LOG_RETAIN_SECS", 24 * 60 * 60)),
            log_retain_entries: env_u64("REPL_LOG_RETAIN", 1_000_000),
            log_alert: env_u64("REPL_LOG_ALERT", 5_000_000),
            log_alert_bytes: env_u64("REPL_LOG_ALERT_BYTES", 256 * 1024 * 1024),
            verify: Duration::from_millis(env_u64("REPL_VERIFY_MS", 30_000)),
            retain_log: true,
            trim_graph: false,
            probe: Duration::from_millis(env_u64("REPL_PROBE_MS", 1_000)),
            sweep: Duration::from_millis(env_u64("REPL_SWEEP_MS", 30_000)),
            map_reload: Duration::from_millis(env_u64("REPL_MAP_RELOAD_MS", 30_000)),
            down: Duration::from_millis(env_u64("REPL_DOWN_MS", 10_000)),
            reallocate_delay: Duration::from_millis(env_u64("REPL_REALLOCATE_DELAY_MS", 60_000)),
            place: env_u64("REPL_PLACE", 1) != 0,
            max_builds_per_node: env_u64("REPL_MAX_BUILDS_PER_NODE", 2) as u32,
            hedge_floor: Duration::from_millis(env_u64("REPL_HEDGE_FLOOR_MS", 20)),
            speculative: speculative_from(env::var("REPL_SPECULATIVE").ok().as_deref()),
            shard_timeout: Duration::from_millis(env_u64("SEARCH_SHARD_TIMEOUT_MS", 2_000)),
            hydrate: Duration::from_millis(env_u64("SEARCH_HYDRATE_MS", 100)),
            p95_target: Duration::from_millis(env_u64("SEARCH_P95_TARGET_MS", 200)),
            graph_copies: env_u64("GRAPH_COPIES", 1) as u32,
            archive_url: env_string("REPL_ARCHIVE_URL", "file://"),
            backup_at: env_string("REPL_BACKUP_AT", "03:00"),
            surreal_user: env_string("SURREAL_USER", "venus"),
            surreal_pass: env_string("SURREAL_PASS", "venus"),
            import_user: env_string("REPL_IMPORT_USER", "_repl_import"),
            import_pass: env_string("REPL_IMPORT_PASS", ""),
            tls_ca: env_string("REPL_TLS_CA", ""),
            max_dump_bytes: env_u64("REPL_MAX_DUMP_BYTES", 4 * 1024 * 1024 * 1024),
        }
    }

    pub(crate) fn import_password(&self) -> &str {
        if self.import_pass.is_empty() {
            &self.surreal_pass
        } else {
            &self.import_pass
        }
    }
}

/// When a second copy is tried for one read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speculative {
    /// After the first copy returns an error.
    Failover,
    /// After the first copy's own p95, when it has not answered yet.
    Hedge,
}

pub(crate) fn speculative_from(value: Option<&str>) -> Speculative {
    match value.map(str::trim) {
        Some(text) if text.eq_ignore_ascii_case("failover") => Speculative::Failover,
        _ => Speculative::Hedge,
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_string(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::{speculative_from, Speculative};

    #[test]
    fn speculative_env() {
        assert_eq!(speculative_from(None), Speculative::Hedge);
        assert_eq!(speculative_from(Some("")), Speculative::Hedge);
        assert_eq!(speculative_from(Some("hedge")), Speculative::Hedge);
        assert_eq!(speculative_from(Some("Hedge")), Speculative::Hedge);
        assert_eq!(speculative_from(Some("failover")), Speculative::Failover);
        assert_eq!(speculative_from(Some("Failover")), Speculative::Failover);
    }
}

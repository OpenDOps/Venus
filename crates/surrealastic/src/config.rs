//! Every default in scale.md, read from an environment variable of that name.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::env;
use std::sync::Once;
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
    /// `REPL_CATCHUP_BYTES`: how many bytes of logged body one catch-up read
    /// brings over the socket at most (review H13). A page of
    /// `REPL_CATCHUP_BATCH` entries is sized first, then its bodies are read
    /// in windows under this budget, so a slice of large entries never
    /// reaches the socket's message cap. An entry larger than the budget is
    /// read alone.
    pub catchup_bytes: u64,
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
    /// `SURREAL_READER_USER` / `SURREAL_READER_PASS`: the user the router's
    /// and the monitor's sockets sign in as (scale-audit M18). `link::ensure`
    /// defines it on every namespace a copy of this process is ensured in,
    /// with the `Viewer` role, so the engine refuses a write over those
    /// sockets. Dev and test default `venus_reader` / `venus_reader`; set both
    /// beside `SURREAL_USER` / `SURREAL_PASS`.
    pub surreal_reader_user: String,
    pub surreal_reader_pass: String,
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
    /// From the environment, refusing a credential that carries a control
    /// character (review M2): `SURREAL_USER`, `SURREAL_PASS`, `REPL_IMPORT_USER`
    /// and `REPL_IMPORT_PASS` reach SurrealDB as an HTTP header or a SurrealQL
    /// literal, where a CR or LF would start a new line.
    pub fn try_from_env() -> anyhow::Result<Self> {
        let cfg = Self::try_from_lookup(|k| env::var(k).ok())?;
        static LOGGED: Once = Once::new();
        LOGGED.call_once(|| {
            eprintln!(
                "surrealastic: config: lease={}ms renew={}ms entry_docs={} entry_bytes={} lag_entries={} lag={}ms catchup_batch={} catchup_bytes={} log_retain={}s log_retain_entries={} log_alert={} log_alert_bytes={} verify={}ms probe={}ms sweep={}ms map_reload={}ms down={}ms reallocate_delay={}ms place={} max_builds_per_node={} hedge_floor={}ms speculative={:?} shard_timeout={}ms hydrate={}ms p95_target={}ms graph_copies={} max_dump_bytes={}",
                cfg.lease.as_millis(),
                cfg.renew.as_millis(),
                cfg.entry_docs,
                cfg.entry_bytes,
                cfg.lag_entries,
                cfg.lag.as_millis(),
                cfg.catchup_batch,
                cfg.catchup_bytes,
                cfg.log_retain.as_secs(),
                cfg.log_retain_entries,
                cfg.log_alert,
                cfg.log_alert_bytes,
                cfg.verify.as_millis(),
                cfg.probe.as_millis(),
                cfg.sweep.as_millis(),
                cfg.map_reload.as_millis(),
                cfg.down.as_millis(),
                cfg.reallocate_delay.as_millis(),
                cfg.place,
                cfg.max_builds_per_node,
                cfg.hedge_floor.as_millis(),
                cfg.speculative,
                cfg.shard_timeout.as_millis(),
                cfg.hydrate.as_millis(),
                cfg.p95_target.as_millis(),
                cfg.graph_copies,
                cfg.max_dump_bytes,
            );
        });
        Ok(cfg)
    }

    /// [`Self::try_from_env`] that refuses a bad credential by panicking: a
    /// process that cannot build its config must not run with the bad value.
    pub fn from_env() -> Self {
        Self::try_from_env().unwrap_or_else(|err| panic!("{err:#}"))
    }

    #[cfg(test)]
    pub(crate) fn from_lookup<F: FnMut(&str) -> Option<String>>(get: F) -> Self {
        Self::try_from_lookup(get).unwrap_or_else(|err| panic!("{err:#}"))
    }

    pub(crate) fn try_from_lookup<F: FnMut(&str) -> Option<String>>(
        mut get: F,
    ) -> anyhow::Result<Self> {
        let cfg = Self {
            lease: Duration::from_millis(lookup_u64_min(&mut get, "REPL_LEASE_MS", 10_000, 1)),
            renew: Duration::from_millis(lookup_u64_min(&mut get, "REPL_RENEW_MS", 3_000, 1)),
            entry_docs: lookup_u32_min(&mut get, "REPL_ENTRY_DOCS", 256, 1),
            entry_bytes: lookup_u32_min(&mut get, "REPL_ENTRY_BYTES", 4 * 1024 * 1024, 1),
            lag_entries: lookup_u64_min(&mut get, "REPL_LAG_MAX", 64, 1),
            lag: Duration::from_millis(lookup_u64_min(&mut get, "REPL_LAG_MAX_MS", 1_000, 1)),
            catchup_batch: lookup_u32_min(&mut get, "REPL_CATCHUP_BATCH", 500, 1),
            catchup_bytes: lookup_u64_min(&mut get, "REPL_CATCHUP_BYTES", 16 * 1024 * 1024, 1),
            log_retain: Duration::from_secs(lookup_u64_min(
                &mut get,
                "REPL_LOG_RETAIN_SECS",
                24 * 60 * 60,
                1,
            )),
            log_retain_entries: lookup_u64_min(&mut get, "REPL_LOG_RETAIN", 1_000_000, 1),
            log_alert: lookup_u64_min(&mut get, "REPL_LOG_ALERT", 5_000_000, 0),
            log_alert_bytes: lookup_u64_min(&mut get, "REPL_LOG_ALERT_BYTES", 256 * 1024 * 1024, 0),
            verify: Duration::from_millis(lookup_u64_min(&mut get, "REPL_VERIFY_MS", 30_000, 0)),
            retain_log: true,
            trim_graph: false,
            probe: Duration::from_millis(lookup_u64_min(&mut get, "REPL_PROBE_MS", 1_000, 1)),
            sweep: Duration::from_millis(lookup_u64_min(&mut get, "REPL_SWEEP_MS", 30_000, 0)),
            map_reload: Duration::from_millis(lookup_u64_min(
                &mut get,
                "REPL_MAP_RELOAD_MS",
                30_000,
                1,
            )),
            down: Duration::from_millis(lookup_u64_min(&mut get, "REPL_DOWN_MS", 10_000, 1)),
            reallocate_delay: Duration::from_millis(lookup_u64_min(
                &mut get,
                "REPL_REALLOCATE_DELAY_MS",
                60_000,
                1,
            )),
            place: lookup_u64_min(&mut get, "REPL_PLACE", 1, 0) != 0,
            max_builds_per_node: lookup_u32_min(&mut get, "REPL_MAX_BUILDS_PER_NODE", 2, 1),
            hedge_floor: Duration::from_millis(lookup_u64_min(
                &mut get,
                "REPL_HEDGE_FLOOR_MS",
                20,
                1,
            )),
            speculative: speculative_from(get("REPL_SPECULATIVE").as_deref()),
            shard_timeout: Duration::from_millis(lookup_u64_min(
                &mut get,
                "SEARCH_SHARD_TIMEOUT_MS",
                2_000,
                1,
            )),
            hydrate: Duration::from_millis(lookup_u64_min(&mut get, "SEARCH_HYDRATE_MS", 100, 1)),
            p95_target: Duration::from_millis(lookup_u64_min(
                &mut get,
                "SEARCH_P95_TARGET_MS",
                200,
                1,
            )),
            graph_copies: lookup_u32_min(&mut get, "GRAPH_COPIES", 1, 1),
            archive_url: lookup_string(&mut get, "REPL_ARCHIVE_URL", "file://"),
            backup_at: lookup_string(&mut get, "REPL_BACKUP_AT", "03:00"),
            surreal_user: lookup_string(&mut get, "SURREAL_USER", "venus"),
            surreal_pass: lookup_string(&mut get, "SURREAL_PASS", "venus"),
            surreal_reader_user: lookup_string(&mut get, "SURREAL_READER_USER", "venus_reader"),
            surreal_reader_pass: lookup_string(&mut get, "SURREAL_READER_PASS", "venus_reader"),
            import_user: lookup_string(&mut get, "REPL_IMPORT_USER", "_repl_import"),
            import_pass: lookup_string(&mut get, "REPL_IMPORT_PASS", ""),
            tls_ca: lookup_string(&mut get, "REPL_TLS_CA", ""),
            max_dump_bytes: lookup_u64_min(
                &mut get,
                "REPL_MAX_DUMP_BYTES",
                4 * 1024 * 1024 * 1024,
                1,
            ),
        };
        validate_credentials(&cfg)?;
        Ok(cfg)
    }

    pub(crate) fn import_password(&self) -> &str {
        if self.import_pass.is_empty() {
            &self.surreal_pass
        } else {
            &self.import_pass
        }
    }
}

/// Refuse a credential with a control character (review M2). `SURREAL_USER`
/// is the first half of Basic auth's `user:pass` pair, so it may not hold `:`
/// either. `REPL_IMPORT_PASS` may be empty (it falls back to `SURREAL_PASS`).
/// The reader pair reaches SurrealQL as a quoted name and an escaped literal
/// (scale-audit M18), never a header.
fn validate_credentials(cfg: &Config) -> anyhow::Result<()> {
    for (name, value) in [
        ("SURREAL_USER", &cfg.surreal_user),
        ("SURREAL_PASS", &cfg.surreal_pass),
        ("SURREAL_READER_USER", &cfg.surreal_reader_user),
        ("SURREAL_READER_PASS", &cfg.surreal_reader_pass),
        ("REPL_IMPORT_USER", &cfg.import_user),
        ("REPL_IMPORT_PASS", &cfg.import_pass),
    ] {
        if let Some(bad) = value.chars().find(|c| c.is_control()) {
            anyhow::bail!("{name} contains a control character {bad:?}; refused");
        }
    }
    if cfg.surreal_user.contains(':') {
        anyhow::bail!("SURREAL_USER contains ':'; refused in Basic credentials");
    }
    Ok(())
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

fn lookup_u64_min<F: FnMut(&str) -> Option<String>>(
    get: &mut F,
    name: &str,
    default: u64,
    min: u64,
) -> u64 {
    let Some(raw) = get(name) else {
        return default;
    };
    match raw.parse::<u64>() {
        Ok(v) if v >= min => v,
        Ok(v) => {
            eprintln!(
                "surrealastic: config {name}={v} is below minimum {min}, using default {default}"
            );
            default
        }
        Err(_) => {
            eprintln!(
                "surrealastic: config {name}={raw:?} is not a valid u64, using default {default}"
            );
            default
        }
    }
}

fn lookup_u32_min<F: FnMut(&str) -> Option<String>>(
    get: &mut F,
    name: &str,
    default: u32,
    min: u32,
) -> u32 {
    let Some(raw) = get(name) else {
        return default;
    };
    match raw.parse::<u64>().ok().and_then(|v| u32::try_from(v).ok()) {
        Some(v) if v >= min => v,
        _ => {
            eprintln!(
                "surrealastic: config {name}={raw:?} out of range [{min}..={}], using default {default}",
                u32::MAX
            );
            default
        }
    }
}

fn lookup_string<F: FnMut(&str) -> Option<String>>(
    get: &mut F,
    name: &str,
    default: &str,
) -> String {
    get(name)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::{speculative_from, Config, Speculative};
    use std::time::Duration;

    #[test]
    fn speculative_env() {
        assert_eq!(speculative_from(None), Speculative::Hedge);
        assert_eq!(speculative_from(Some("")), Speculative::Hedge);
        assert_eq!(speculative_from(Some("hedge")), Speculative::Hedge);
        assert_eq!(speculative_from(Some("Hedge")), Speculative::Hedge);
        assert_eq!(speculative_from(Some("failover")), Speculative::Failover);
        assert_eq!(speculative_from(Some("Failover")), Speculative::Failover);
    }

    #[test]
    fn config_knobs_reject_zero_and_u32_wrap() {
        let zero = Config::from_lookup(|_| Some("0".to_string()));
        assert!(zero.lease > Duration::ZERO);
        assert!(zero.renew > Duration::ZERO);
        assert!(zero.entry_docs >= 1);
        assert!(zero.entry_bytes >= 1);
        assert!(zero.lag_entries >= 1);
        assert!(zero.lag > Duration::ZERO);
        assert!(zero.catchup_batch >= 1);
        assert_eq!(zero.catchup_bytes, 16 * 1024 * 1024);
        assert!(zero.log_retain > Duration::ZERO);
        assert!(zero.log_retain_entries >= 1);
        assert!(zero.probe > Duration::ZERO);
        assert!(zero.map_reload > Duration::ZERO);
        assert!(zero.down > Duration::ZERO);
        assert!(zero.reallocate_delay > Duration::ZERO);
        assert!(zero.max_builds_per_node >= 1);
        assert!(zero.hedge_floor > Duration::ZERO);
        assert!(zero.shard_timeout > Duration::ZERO);
        assert!(zero.hydrate > Duration::ZERO);
        assert!(zero.p95_target > Duration::ZERO);
        assert!(zero.graph_copies >= 1);
        assert!(zero.max_dump_bytes >= 1);
        // Knobs explicitly documented as 0 = off / never remain 0.
        assert_eq!(zero.log_alert, 0);
        assert_eq!(zero.log_alert_bytes, 0);
        assert_eq!(zero.verify, Duration::ZERO);
        assert_eq!(zero.sweep, Duration::ZERO);
        assert!(!zero.place);

        // u32 overflow values must not wrap silently (4294967296 -> 0, 4294967297 -> 1, u64::MAX -> u32::MAX).
        let wrap_zero = Config::from_lookup(|_| Some("4294967296".to_string()));
        assert_eq!(wrap_zero.entry_docs, 256);
        assert_eq!(wrap_zero.entry_bytes, 4 * 1024 * 1024);
        assert_eq!(wrap_zero.catchup_batch, 500);
        assert_eq!(wrap_zero.max_builds_per_node, 2);
        assert_eq!(wrap_zero.graph_copies, 1);

        let wrap_one = Config::from_lookup(|_| Some("4294967297".to_string()));
        assert_eq!(wrap_one.entry_docs, 256);
        assert_eq!(wrap_one.entry_bytes, 4 * 1024 * 1024);
        assert_eq!(wrap_one.catchup_batch, 500);
        assert_eq!(wrap_one.max_builds_per_node, 2);
        assert_eq!(wrap_one.graph_copies, 1);

        let max = Config::from_lookup(|_| Some(u64::MAX.to_string()));
        assert_eq!(max.entry_docs, 256);
        assert_eq!(max.entry_bytes, 4 * 1024 * 1024);
        assert_eq!(max.catchup_batch, 500);
        assert_eq!(max.max_builds_per_node, 2);
        assert_eq!(max.graph_copies, 1);
        assert!(max.lease > Duration::ZERO);
    }

    #[test]
    fn catchup_bytes_default_and_override() {
        let defaults = Config::from_lookup(|_| None);
        assert_eq!(defaults.catchup_bytes, 16 * 1024 * 1024);
        let custom = Config::from_lookup(|k| {
            (k == "REPL_CATCHUP_BYTES").then(|| (8 * 1024 * 1024).to_string())
        });
        assert_eq!(custom.catchup_bytes, 8 * 1024 * 1024);
        let bad = Config::from_lookup(|k| (k == "REPL_CATCHUP_BYTES").then(|| "nope".to_string()));
        assert_eq!(bad.catchup_bytes, 16 * 1024 * 1024);
    }

    /// Review M2: every credential knob refuses a control character; a clean
    /// one passes, and `REPL_IMPORT_PASS` may stay empty.
    #[test]
    fn from_lookup_refuses_credentials_with_control_chars() {
        for name in [
            "SURREAL_USER",
            "SURREAL_PASS",
            "SURREAL_READER_USER",
            "SURREAL_READER_PASS",
            "REPL_IMPORT_USER",
            "REPL_IMPORT_PASS",
        ] {
            for bad in ["venus\r\nX-Injected: 1", "venus\n", "ve\0nus", "ve\tus"] {
                let err = Config::try_from_lookup(|k| (k == name).then(|| bad.to_string()))
                    .expect_err("a credential with a control character must be refused");
                let text = format!("{err:#}");
                assert!(text.contains(name), "{name}: {text}");
            }
        }
        let err = Config::try_from_lookup(|k| (k == "SURREAL_USER").then(|| "a:b".to_string()))
            .expect_err("':' in SURREAL_USER must be refused");
        assert!(format!("{err:#}").contains("SURREAL_USER"), "{err:#}");
        let ok = Config::try_from_lookup(|_| None).expect("defaults are valid");
        assert_eq!(ok.surreal_user, "venus");
        assert_eq!(ok.import_pass, "");
    }

    /// scale-audit M18: the reader pair has dev defaults of the root pair's
    /// shape, reads its two variables, and falls back on an empty value like
    /// `SURREAL_USER`.
    #[test]
    fn reader_credentials_default_and_override() {
        let defaults = Config::from_lookup(|_| None);
        assert_eq!(defaults.surreal_reader_user, "venus_reader");
        assert_eq!(defaults.surreal_reader_pass, "venus_reader");
        let custom = Config::from_lookup(|k| match k {
            "SURREAL_READER_USER" => Some("graph_reader".to_string()),
            "SURREAL_READER_PASS" => Some("p'ass\\word".to_string()),
            _ => None,
        });
        assert_eq!(custom.surreal_reader_user, "graph_reader");
        assert_eq!(custom.surreal_reader_pass, "p'ass\\word");
        let empty = Config::from_lookup(|k| (k == "SURREAL_READER_PASS").then(String::new));
        assert_eq!(empty.surreal_reader_pass, "venus_reader");
    }

    #[test]
    #[ignore]
    fn from_env_child() {
        let _ = Config::from_env();
    }

    #[test]
    fn from_env_refuses_surreal_user_with_cr() {
        let exe = std::env::current_exe().expect("current test binary");
        let output = std::process::Command::new(exe)
            .env("SURREAL_USER", "venus\r\nX-Injected: 1")
            .args([
                "--ignored",
                "--exact",
                "config::tests::from_env_child",
                "--nocapture",
            ])
            .output()
            .expect("spawn from_env_child");
        assert!(
            !output.status.success(),
            "Config::from_env must refuse SURREAL_USER containing CR; stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

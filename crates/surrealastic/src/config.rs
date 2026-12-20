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
    /// `SURREAL_USER` / `SURREAL_PASS`: the root pair every node is started
    /// with (`venus`/`venus` in dev, Compose's `${SURREAL_PASS:-venus}`). A node
    /// off loopback is refused on the default password
    /// (`Config::check_node_url`, scale-audit L1).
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
    /// `REPL_SNAPSHOT_DEADLINE_MS`: the overall bound on one HTTP request of a
    /// snapshot — the export, the sign-in, the import — on top of the 120 s
    /// per-read timeout (scale-audit M16). A source that trickles a byte at a
    /// time, or a black hole, holds the copy lock and a build slot for at most
    /// this long. Default 30 min. Every other HTTP request (`/version`) gets
    /// the same bound.
    pub snapshot_deadline: Duration,
    /// `REPL_SPOOL_DIR`: the directory an export is spooled in, on a disk the
    /// operator chooses (scale-audit M16); a private subdirectory is made in
    /// it per export. Empty is the process's temp directory, a tmpfs (RAM) in
    /// many containers.
    pub spool_dir: Option<std::path::PathBuf>,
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
                "surrealastic: config: lease={}ms renew={}ms entry_docs={} entry_bytes={} lag_entries={} lag={}ms catchup_batch={} catchup_bytes={} log_retain={}s log_retain_entries={} log_alert={} log_alert_bytes={} verify={}ms probe={}ms sweep={}ms map_reload={}ms down={}ms reallocate_delay={}ms place={} max_builds_per_node={} hedge_floor={}ms speculative={:?} shard_timeout={}ms hydrate={}ms p95_target={}ms graph_copies={} max_dump_bytes={} snapshot_deadline={}ms spool_dir={:?}",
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
                cfg.snapshot_deadline.as_millis(),
                cfg.spool_dir,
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
        let spool_dir = lookup_string(&mut get, "REPL_SPOOL_DIR", "");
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
            surreal_user: lookup_string(&mut get, "SURREAL_USER", DEFAULT_USER),
            surreal_pass: lookup_string(&mut get, "SURREAL_PASS", DEFAULT_PASS),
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
            snapshot_deadline: Duration::from_millis(lookup_u64_min(
                &mut get,
                "REPL_SNAPSHOT_DEADLINE_MS",
                30 * 60 * 1000,
                1,
            )),
            spool_dir: (!spool_dir.is_empty()).then(|| std::path::PathBuf::from(spool_dir)),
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

    /// The root password is the dev default `venus` (scale-audit L1): the
    /// password Compose starts every node with (`${SURREAL_PASS:-venus}`), so
    /// the one anyone can guess. `SURREAL_USER` may be anything: the password
    /// is the secret, and a non-default one is accepted.
    pub(crate) fn default_password(&self) -> bool {
        self.surreal_pass == DEFAULT_PASS
    }

    /// Refuse a node url this process may not talk to (scale-audit L1), before
    /// any socket is opened to it. Loopback (`127.0.0.0/8`, `::1`, `localhost`)
    /// is dev: any scheme and the default password are allowed there. A node
    /// off loopback needs `wss://` or `https://`, and a password of the
    /// operator's own; both refusals are named at once.
    /// [`crate::link::dial_as`] and `crate::http` ask this for every socket,
    /// and [`crate::monitor::check_nodes`] for every node row at start.
    pub(crate) fn check_node_url(&self, url: &str) -> anyhow::Result<()> {
        if node_host(url).is_some_and(is_loopback_host) {
            return Ok(());
        }
        let mut refused = Vec::new();
        if !tls_scheme(url) {
            refused.push(
                "its scheme is plaintext: a node that is not on 127.0.0.0/8, ::1 or \
                 localhost needs wss:// or https://",
            );
        }
        if self.default_password() {
            refused.push("SURREAL_PASS is the default venus: set a password of your own");
        }
        if !refused.is_empty() {
            anyhow::bail!(
                "node {url} is off loopback, refused: {}",
                refused.join("; ")
            );
        }
        Ok(())
    }
}

/// The dev default of `SURREAL_USER` / `SURREAL_PASS`.
const DEFAULT_USER: &str = "venus";
const DEFAULT_PASS: &str = "venus";

/// The host of a node url as the dial and the HTTP paths read it: after the
/// scheme (from the start when there is none, which both dial as plaintext),
/// up to the port, without the brackets of an IPv6 literal. `None` for a
/// scheme neither path dials.
fn node_host(url: &str) -> Option<&str> {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => ("", url),
    };
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "" | "ws" | "wss" | "http" | "https"
    ) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if let Some(ipv6) = authority.strip_prefix('[') {
        return ipv6.split(']').next();
    }
    Some(match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            host
        }
        _ => authority,
    })
}

/// `127.0.0.0/8`, `::1`, or the name `localhost` in any case. Any other
/// spelling of a loopback address (a trailing dot, another name that resolves
/// to it) is not loopback here: it is refused, the safe side.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
        || host
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Whether the url names `wss://` or `https://`.
fn tls_scheme(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("wss") || scheme.eq_ignore_ascii_case("https")
    })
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
        assert!(zero.snapshot_deadline > Duration::ZERO);
        // scale-audit M16: the deadline is a knob with a default and a floor.
        let own = Config::from_lookup(|k| {
            (k == "REPL_SNAPSHOT_DEADLINE_MS")
                .then(|| "1500".to_string())
                .or_else(|| (k == "REPL_SPOOL_DIR").then(|| "/var/tmp/spool".to_string()))
        });
        assert_eq!(own.snapshot_deadline, Duration::from_millis(1500));
        assert_eq!(
            own.spool_dir.as_deref(),
            Some(std::path::Path::new("/var/tmp/spool"))
        );
        assert_eq!(
            Config::from_lookup(|_| None).snapshot_deadline,
            Duration::from_secs(30 * 60),
            "the default is 30 min"
        );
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

    /// scale-audit L1: a node off loopback is refused on a plaintext url and
    /// on the default password, both named at once; loopback is dev (any
    /// scheme, the default password); off loopback, TLS and a password of the
    /// operator's own are accepted, whatever `SURREAL_USER` is.
    #[test]
    fn node_url_off_loopback_needs_tls_and_its_own_password() {
        let defaults = Config::from_lookup(|_| None);
        assert!(defaults.default_password());
        for url in [
            "http://127.0.0.1:28731",
            "ws://127.0.0.1:28731",
            "127.0.0.1:28731",
            "ws://127.0.0.1:28731/rpc",
            "http://localhost:28731",
            "ws://LOCALHOST:28731",
            "http://[::1]:28731",
            "ws://127.5.4.3:28731",
        ] {
            defaults
                .check_node_url(url)
                .unwrap_or_else(|err| panic!("loopback {url} must be allowed: {err:#}"));
        }
        for url in [
            "ws://10.0.0.5:8000",
            "http://10.0.0.5:8000",
            "10.0.0.5:8000",
            "ws://node-1:8000",
            "ws://192.0.2.1:9",
            "ws://0.0.0.0:8000",
            "ws://10.0.0.5:x",
        ] {
            let err = format!("{:#}", defaults.check_node_url(url).expect_err(url));
            assert!(
                err.contains(url) && err.contains("off loopback") && err.contains("wss://"),
                "{url}: {err}"
            );
        }
        // TLS alone does not excuse the default password; both refusals are named at once.
        let tls = format!(
            "{:#}",
            defaults.check_node_url("wss://10.0.0.5:8000").unwrap_err()
        );
        assert!(
            tls.contains("SURREAL_PASS") && !tls.contains("plaintext"),
            "{tls}"
        );
        let both = format!(
            "{:#}",
            defaults.check_node_url("ws://10.0.0.5:8000").unwrap_err()
        );
        assert!(
            both.contains("plaintext") && both.contains("SURREAL_PASS"),
            "{both}"
        );

        let own = Config::from_lookup(|k| (k == "SURREAL_PASS").then(|| "s3cret".to_string()));
        assert!(!own.default_password());
        for url in [
            "wss://10.0.0.5:8000",
            "https://node-1:8000",
            "ws://127.0.0.1:28731",
        ] {
            own.check_node_url(url)
                .unwrap_or_else(|err| panic!("{url}: {err:#}"));
        }
        let err = format!(
            "{:#}",
            own.check_node_url("ws://10.0.0.5:8000")
                .expect_err("plaintext off loopback")
        );
        assert!(
            err.contains("wss://") && !err.contains("SURREAL_PASS"),
            "{err}"
        );
        // The user alone does not make the password the operator's.
        let renamed = Config::from_lookup(|k| (k == "SURREAL_USER").then(|| "root".to_string()));
        let err = format!(
            "{:#}",
            renamed
                .check_node_url("wss://10.0.0.5:8000")
                .expect_err("the default password off loopback")
        );
        assert!(
            err.contains("SURREAL_PASS") && !err.contains("plaintext"),
            "{err}"
        );
    }

    /// scale-audit L1: the host is read as the dial and the HTTP paths read
    /// the url. A port that is not a number, or an IPv6 literal without its
    /// brackets, is not loopback: refused, the safe side.
    #[test]
    fn node_host_reads_scheme_port_and_ipv6() {
        use super::node_host;
        assert_eq!(node_host("ws://127.0.0.1:28731"), Some("127.0.0.1"));
        assert_eq!(node_host("http://127.0.0.1:28731/"), Some("127.0.0.1"));
        assert_eq!(node_host("wss://node-1:8000/rpc?x"), Some("node-1"));
        assert_eq!(node_host("127.0.0.1:28731"), Some("127.0.0.1"));
        assert_eq!(node_host("ws://host"), Some("host"));
        assert_eq!(node_host("ws://[::1]:8000"), Some("::1"));
        assert_eq!(node_host("ws://[::1]"), Some("::1"));
        assert_eq!(node_host("ws://u:p@127.0.0.1:8000"), Some("127.0.0.1"));
        assert_eq!(node_host("ws://10.0.0.5:x"), Some("10.0.0.5:x"));
        assert_eq!(node_host("ws://::1:8000"), Some("::1:8000"));
        assert_eq!(node_host("ftp://127.0.0.1:21"), None);
        assert_eq!(node_host("ws://"), Some(""));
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

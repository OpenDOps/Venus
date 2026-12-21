//! One WebSocket per node. Writes go through the guarded script only.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{BTreeMap, HashMap};
#[cfg(feature = "fault")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use surrealdb::engine::remote::ws::{Client, Ws, Wss};
use surrealdb::opt::auth::{Namespace, Root};
use surrealdb::opt::Config as SdConfig;
use surrealdb::opt::WebsocketConfig;
use surrealdb::Surreal;
use tokio::sync::Mutex;

use crate::config::Config;
use crate::guard::{classify, script, ApplyReply, ApplyStatus, Entry, FIRST_BODY_STATEMENT};

pub struct Conn {
    db: Surreal<Client>,
    gate: Mutex<()>,
    url: String,
    /// The namespace a read-only socket signed in to. `None`: the root
    /// sign-in, the live write socket and the maintenance pool (scale-audit M18).
    namespace: Option<String>,
    /// The read-only user `ensure` gives every namespace of this socket, and
    /// its password: the `SURREAL_READER_*` pair the socket was dialed with.
    reader: (String, String),
    /// Next `_repl:state` read throws once, so a claim cannot treat a failed
    /// statement as an empty copy (recover-5 H1).
    #[cfg(feature = "fault")]
    fail_state: AtomicBool,
    /// Every `_repl:state` read throws until cleared. A claim then leaves the
    /// copy unseen instead of hanging on a paused node (recover-5 H5).
    #[cfg(feature = "fault")]
    hold_state: AtomicBool,
    /// `_repl:state` reads wait until cleared. A claim must not reach a node
    /// Postgres already calls down (recover-5 M3).
    #[cfg(feature = "fault")]
    block_state: AtomicBool,
    /// How many `_repl:state` reads entered the wait.
    #[cfg(feature = "fault")]
    block_hits: std::sync::atomic::AtomicU64,
}

impl Conn {
    /// True when no query currently holds this socket's gate.
    pub(crate) fn is_idle(&self) -> bool {
        self.gate.try_lock().is_ok()
    }
}

/// Why a send to a copy failed. Classified from the `surrealdb::Error` variant
/// while the type is still known, not from the error text.
#[derive(Debug)]
pub enum SendError {
    Transport(anyhow::Error),
    Resource(anyhow::Error),
    Body(anyhow::Error),
}

impl SendError {
    pub fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }

    pub fn is_resource(&self) -> bool {
        matches!(self, Self::Resource(_))
    }

    /// The error this one carries. Its text is this one's `Display`; it is no
    /// source of it, so a marker it holds is read through here.
    fn cause(&self) -> Option<&anyhow::Error> {
        match self {
            Self::Transport(err) | Self::Resource(err) | Self::Body(err) => Some(err),
        }
    }

    fn from_query(msg: impl std::fmt::Display) -> Self {
        let msg = msg.to_string();
        if resource_message(&msg) || transient_message(&msg) {
            Self::Resource(anyhow::anyhow!(msg))
        } else {
            Self::Body(anyhow::anyhow!(msg))
        }
    }

    fn from_db(db: &surrealdb::error::Db) -> Self {
        use surrealdb::error::Db;
        match db {
            Db::Io(_)
            | Db::Ds(_)
            | Db::Tx(_)
            | Db::TxFailure
            | Db::QueryBeyondMemoryThreshold
            | Db::TxRetryable
            | Db::QueryTimedout
            | Db::QueryCancelled => Self::Resource(anyhow::anyhow!(db.to_string())),
            Db::Thrown(_) | Db::FieldCheck { .. } | Db::FieldReadonly { .. } => {
                Self::Body(anyhow::anyhow!(db.to_string()))
            }
            other => Self::from_query(other),
        }
    }

    fn from_api(api: &surrealdb::error::Api) -> Self {
        use surrealdb::error::Api;
        match api {
            Api::Ws(_)
            | Api::Http(_)
            | Api::ConnectionUninitialised
            | Api::InternalError(_)
            | Api::InvalidUrl(_)
            | Api::Scheme(_) => Self::Transport(anyhow::anyhow!(api.to_string())),
            Api::Query(msg) => Self::from_query(msg),
            Api::RawQuery(msg) => Self::from_query(msg),
            other => Self::Body(anyhow::anyhow!(other.to_string())),
        }
    }
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(err) | Self::Resource(err) | Self::Body(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for SendError {}

impl From<surrealdb::Error> for SendError {
    fn from(err: surrealdb::Error) -> Self {
        match &err {
            surrealdb::Error::Api(api) => Self::from_api(api),
            surrealdb::Error::Db(db) => Self::from_db(db),
        }
    }
}

/// A state of the engine, not of the body, that passes on its own: a
/// transaction conflict, a cancelled transaction, a server starting or
/// stopping, a timeout (review M7). Resent like a resource error, so a copy is
/// not `refused` for it.
fn transient_message(msg: &str) -> bool {
    let text = msg.to_ascii_lowercase();
    [
        "can be retried",
        "read or write conflict",
        "transaction conflict",
        "cancelled",
        "canceled",
        "shutting down",
        "not ready",
        "timed out",
        "exceeded the timeout",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Disk, memory, or transaction size. Only applied to a query/database error.
fn resource_message(msg: &str) -> bool {
    let text = msg.to_ascii_lowercase();
    [
        "no space left",
        "disk full",
        "out of memory",
        "cannot allocate",
        "transaction is too large",
        "transaction too large",
        "too many open files",
        "i/o error",
        "memory threshold",
        "read-and-deletion-only",
        "datastore",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

pub(crate) fn is_engine_or_io_text(msg: &str) -> bool {
    resource_message(msg) || transient_message(msg)
}

/// Why the engine refused a body, when `err` is that: the same line `SendError`
/// draws between `Body` and the rest, for a failure that has already lost the
/// variant (a refill's `run_body`, scale-audit M7, D6). A body error that is
/// not an engine or IO state, as the writer's own check reads it; the engine's
/// text.
pub(crate) fn body_refusal(err: &anyhow::Error) -> Option<String> {
    // The wrapper, not the root: it names its own `Db`/`Api` error as the
    // source, so that is what the chain ends in.
    let cause = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<surrealdb::Error>())?;
    let refused = match cause {
        surrealdb::Error::Db(db) => matches!(SendError::from_db(db), SendError::Body(_)),
        surrealdb::Error::Api(api) => matches!(SendError::from_api(api), SendError::Body(_)),
    };
    let text = cause.to_string();
    (refused && !is_engine_or_io_text(&text)).then_some(text)
}

fn transport_context(err: impl std::fmt::Display, what: &str) -> anyhow::Error {
    anyhow::Error::from(SendError::Transport(anyhow::anyhow!("{err:#}"))).context(what.to_string())
}

/// The largest message a node may send this process over one WebSocket, on
/// the live socket and on the maintenance sockets alike (review H13). The
/// SDK's default, set here as a design constant: it must stay above the
/// largest reply one read can produce, which is a catch-up window of at most
/// `REPL_CATCHUP_BYTES` (16 MiB), or for an entry over that budget one entry
/// of at most `REPL_ENTRY_BYTES` (4 MiB).
const MAX_MESSAGE_BYTES: usize = 64 << 20;

/// The SDK connection config every socket is dialed with.
fn socket_config() -> anyhow::Result<SdConfig> {
    SdConfig::new()
        .websocket(WebsocketConfig::new().max_message_size(MAX_MESSAGE_BYTES))
        .map(|sd| sd.query_timeout(Duration::from_secs(8)))
        .map_err(|err| transport_context(err, "websocket config"))
}

/// Bound on connecting and signing in to a node: one budget for both, on
/// every socket this process dials (scale-audit L8). The same as a send's
/// bound (`LaneCopy::send`): a node that would answer a send in time is never
/// declared unanswered, and one that drops packets costs this once per probe
/// interval instead of once per queued entry (the negative cache answers the
/// rest). The SDK's `query_timeout` does not reach the WebSocket engine
/// (surrealdb 2.7 reads it in the local engines only), so without this a dial
/// to an address that drops packets waits for the kernel's connect timeout.
/// Not the read's 400 ms (`PROBE_DIAL`) nor the monitor's 2 s: under load a
/// loopback container took 0.9–1.9 s to accept a connection and more than 2 s
/// right after a restart, and a 2 s bound marked such copies `refused`
/// (`L8.md`, 2026-12-21). On loopback a paused container drops the SYN and is
/// [`Unanswered`] here; a stopped one resets it and is refused at once.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(8);

/// How long an unanswered dial is kept for at most, whatever the probe
/// interval: a `REPL_PROBE_MS` of a minute (tests slow resends with it) must
/// not keep a node undialed for a minute after it came back.
pub(crate) const KEPT_MAX: Duration = Duration::from_secs(2);

/// The node did not finish connecting or signing in within [`DIAL_TIMEOUT`]:
/// it dropped the packets (a pause, a partition) rather than refusing the
/// connection. A transport error, so the copy counts as not reached and the
/// router ejects the node; and one a claim read tells from a refusal: a
/// paused copy stays unseen, a stopped host is gone (`read_one`,
/// `refused_host`). Its text says the dial timed out, as the writer's resend
/// ladder reads a send that did not answer (`is_timeout`, review H2).
#[derive(Debug)]
pub(crate) struct Unanswered;

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the node did not answer within {DIAL_TIMEOUT:?}: the dial timed out"
        )
    }
}

impl std::error::Error for Unanswered {}

pub(crate) fn unanswered(err: &anyhow::Error) -> bool {
    // A `SendError` carries its cause as text, not as a source: look inside it.
    err.chain().any(|cause| {
        cause.is::<Unanswered>()
            || cause
                .downcast_ref::<SendError>()
                .and_then(SendError::cause)
                .is_some_and(unanswered)
    })
}

/// A send to a copy that failed on the way: a transport error in the chain.
pub(crate) fn transport(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<SendError>()
            .is_some_and(SendError::is_transport)
    })
}

/// Who a socket signs in as (scale-audit M18). The live write socket, the
/// maintenance pool and the snapshot connections are `Root`: they write. The
/// router's and the monitor's sockets are `Reader`: the namespace's `Viewer`
/// user that [`ensure`] defines on every copy, so the engine itself refuses a
/// write over them.
#[derive(Clone, Copy)]
pub(crate) enum Signin<'a> {
    Root,
    Reader { namespace: &'a str },
}

/// A sign-in the node refused: an unknown user or a wrong password. The node
/// answered, so it is neither a transport nor a resource error: the router
/// returns it as the read's error and keeps the node eligible, and the monitor
/// counts the node as alive.
#[derive(Debug)]
pub(crate) struct SigninRefused {
    text: String,
}

impl std::fmt::Display for SigninRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "signin refused: {}", self.text)
    }
}

impl std::error::Error for SigninRefused {}

pub(crate) fn signin_refused(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| cause.is::<SigninRefused>())
}

pub(crate) async fn dial_as(
    url: &str,
    config: &Config,
    who: Signin<'_>,
) -> anyhow::Result<Surreal<Client>> {
    // A node off loopback on a plaintext url, or on the default password, is
    // not dialed at all (scale-audit L1). A transport error, so the copy
    // counts as not reached, the router ejects the node and fails over, and
    // the monitor counts the node as down.
    config
        .check_node_url(url)
        .map_err(|err| transport_context(err, "refused node url"))?;
    let sd = socket_config()?;
    // The connect and the sign-in share one budget (scale-audit L8): past it
    // the node dropped the packets, and the dial is `Unanswered`.
    tokio::time::timeout(DIAL_TIMEOUT, connect_and_sign_in(url, config, sd, who))
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::Error::from(SendError::Transport(
                anyhow::Error::new(Unanswered).context(format!("dial {url}")),
            )))
        })
}

/// A phase of a dial that took this long is logged: an operator who sees a
/// copy `refused` for unanswered dials wants to know which phase was slow.
const SLOW_DIAL: Duration = Duration::from_millis(500);

/// Logs one phase of a dial of `url` when it ends or is abandoned past
/// [`SLOW_DIAL`].
struct DialTrace<'a> {
    url: &'a str,
    phase: &'static str,
    started: std::time::Instant,
    done: bool,
}

impl Drop for DialTrace<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        if elapsed >= SLOW_DIAL {
            eprintln!(
                "surrealastic: dial {}: {} {}",
                self.url,
                self.phase,
                if self.done {
                    format!("took {elapsed:?}")
                } else {
                    format!("not done after {elapsed:?}")
                }
            );
        }
    }
}

/// The connect and the sign-in of one socket, with no bound of their own.
async fn connect_and_sign_in(
    url: &str,
    config: &Config,
    sd: SdConfig,
    who: Signin<'_>,
) -> anyhow::Result<Surreal<Client>> {
    let mut connect = DialTrace {
        url,
        phase: "connect",
        started: std::time::Instant::now(),
        done: false,
    };
    let db = if let Some(rest) = url.strip_prefix("wss://") {
        let addr = rest.trim_end_matches('/');
        let tls = tls_config(&config.tls_ca)?;
        let sd = sd.rustls(tls);
        Surreal::new::<Wss>((addr, sd))
            .await
            .map_err(|err| transport_context(err, &format!("wss {addr}")))?
    } else if url.starts_with("https://") {
        anyhow::bail!("refusing to downgrade {url} to plaintext ws://; use wss:// for TLS");
    } else {
        let rest = if let Some(rest) = url
            .strip_prefix("ws://")
            .or_else(|| url.strip_prefix("http://"))
        {
            rest
        } else if url.contains("://") {
            anyhow::bail!(
                "unsupported node url scheme in {url}; expected http://, ws://, or wss://"
            );
        } else {
            url
        };
        let addr = rest.trim_end_matches('/');
        Surreal::new::<Ws>((addr, sd))
            .await
            .map_err(|err| transport_context(err, &format!("ws {addr}")))?
    };
    connect.done = true;
    drop(connect);
    let mut sign_in = DialTrace {
        url,
        phase: "sign-in",
        started: std::time::Instant::now(),
        done: false,
    };
    let signed_in = match who {
        Signin::Root => {
            db.signin(Root {
                username: &config.surreal_user,
                password: &config.surreal_pass,
            })
            .await
        }
        Signin::Reader { namespace } => {
            db.signin(Namespace {
                namespace,
                username: &config.surreal_reader_user,
                password: &config.surreal_reader_pass,
            })
            .await
        }
    };
    sign_in.done = true;
    drop(sign_in);
    if let Err(err) = signed_in {
        // A node starting or stopping refuses nothing: its sign-in fails the
        // way any other query on it does, and the next dial tries again.
        let text = format!("{err:#}");
        if transient_message(&text) {
            return Err(transport_context(err, "signin"));
        }
        return Err(anyhow::Error::new(SigninRefused { text }));
    }
    Ok(db)
}

pub(crate) fn tls_config(ca_path: &str) -> anyhow::Result<rustls::ClientConfig> {
    if ca_path.is_empty() {
        anyhow::bail!("REPL_TLS_CA is empty; set REPL_TLS_CA to a PEM CA bundle for TLS nodes");
    }
    let pem = std::fs::read_to_string(ca_path).with_context(|| format!("read CA {ca_path}"))?;
    let mut roots = rustls::RootCertStore::empty();
    let mut reader = std::io::BufReader::new(pem.as_bytes());
    for cert in rustls_pemfile::certs(&mut reader) {
        roots.add(cert.context("parse CA")?).context("add CA")?;
    }
    let provider = rustls::crypto::ring::default_provider();
    Ok(rustls::ClientConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .context("tls versions")?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// Connect with an explicit PEM (the TLS test). `None` uses web PKI roots only.
pub async fn dial_wss(
    addr: &str,
    ca_pem: Option<&str>,
    user: &str,
    pass: &str,
) -> anyhow::Result<()> {
    let sd = if let Some(pem) = ca_pem {
        let mut roots = rustls::RootCertStore::empty();
        let mut reader = std::io::BufReader::new(pem.as_bytes());
        for cert in rustls_pemfile::certs(&mut reader) {
            roots.add(cert.context("parse CA")?).context("add CA")?;
        }
        let provider = rustls::crypto::ring::default_provider();
        let tls = rustls::ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .context("tls versions")?
            .with_root_certificates(roots)
            .with_no_client_auth();
        SdConfig::new().rustls(tls)
    } else {
        SdConfig::new()
    };
    let db = Surreal::new::<Wss>((addr, sd))
        .await
        .map_err(|err| transport_context(err, &format!("wss {addr}")))?;
    db.signin(Root {
        username: user,
        password: pass,
    })
    .await
    .map_err(|err| transport_context(err, "signin"))?;
    Ok(())
}

pub(crate) async fn dial_conn(
    url: &str,
    config: &Config,
    dials: &std::sync::atomic::AtomicU64,
) -> anyhow::Result<Arc<Conn>> {
    dial_conn_as(url, config, Signin::Root, dials).await
}

pub(crate) async fn dial_conn_as(
    url: &str,
    config: &Config,
    who: Signin<'_>,
    dials: &std::sync::atomic::AtomicU64,
) -> anyhow::Result<Arc<Conn>> {
    dials.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let namespace = match who {
        Signin::Root => None,
        Signin::Reader { namespace } => Some(namespace.to_string()),
    };
    Ok(Arc::new(Conn {
        db: dial_as(url, config, who).await?,
        gate: Mutex::new(()),
        url: url.to_string(),
        namespace,
        reader: (
            config.surreal_reader_user.clone(),
            config.surreal_reader_pass.clone(),
        ),
        #[cfg(feature = "fault")]
        fail_state: AtomicBool::new(false),
        #[cfg(feature = "fault")]
        hold_state: AtomicBool::new(false),
        #[cfg(feature = "fault")]
        block_state: AtomicBool::new(false),
        #[cfg(feature = "fault")]
        block_hits: std::sync::atomic::AtomicU64::new(0),
    }))
}

/// The dials of one process, per node (scale-audit L8). One dial in flight at
/// a time per socket class ([`DialGate::lock`]): every lane of a node used to
/// dial it concurrently after a `disconnect`, each connecting and signing in
/// on its own. And the negative cache of the write path
/// ([`DialGate::withheld`]): a dial that did not answer is kept for one probe
/// interval, so a node that drops packets is not dialed again per send
/// meanwhile. The live sends are answered by it; the live sockets and the
/// maintenance pool feed it. A pool caller is never answered by it (its own
/// bound stands, and the node must be dialed the moment it is back), nor are
/// the router's and the monitor's sockets (their own bounds decide, and they
/// eject on their own). A `tokio::sync::OnceCell` per node would make every
/// waiter after a failure redial it in turn; the lock plus the kept verdict
/// makes them share it.
#[derive(Default)]
pub(crate) struct DialGate {
    /// Per class and node (or pool key): the dial lock.
    locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Per node: the dial that did not answer last, and until when that stands.
    negative: std::sync::Mutex<HashMap<String, Negative>>,
}

/// The single-flight key of one socket class on one node (or pool key). A node
/// id is `[0-9]+` and the reader pools' key is `node \u{1f} namespace`, so the
/// separator cannot be in the class.
fn dial_key(class: &str, key: &str) -> String {
    format!("{class}\u{1f}{key}")
}

/// One node's last dial that did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Negative {
    /// The url it was to. A node whose url changed is dialed.
    url: String,
    /// The dial ended at `at`; it is kept until here.
    until: std::time::Instant,
}

/// Whether a dial to `url` on a node whose last unanswered dial is `negative`
/// is answered by that at `now` instead of going out.
fn withheld(negative: Option<&Negative>, url: &str, now: std::time::Instant) -> bool {
    negative.is_some_and(|kept| kept.url == url && now < kept.until)
}

/// The error a caller gets instead of a dial that is kept: a transport error,
/// and `Unanswered`, so a claim read still tells a pause from a stopped host.
pub(crate) fn kept_error(node: &str) -> anyhow::Error {
    anyhow::Error::from(SendError::Transport(
        anyhow::Error::new(Unanswered).context(format!(
            "dial {node}: its last dial did not answer; kept for a probe interval"
        )),
    ))
}

impl DialGate {
    /// Take the dial lock of `class` on `key`: one dial at a time. Held
    /// across the dial, so the next caller finds the socket in the map, or
    /// the failure kept.
    pub(crate) async fn lock(&self, class: &str, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(|err| err.into_inner());
            Arc::clone(
                locks
                    .entry(dial_key(class, key))
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    /// Whether the dial of `node` to `url` at `now` is answered by the one
    /// kept: the node did not answer within the probe interval.
    pub(crate) fn withheld(&self, node: &str, url: &str, now: std::time::Instant) -> bool {
        let negative = self.negative.lock().unwrap_or_else(|err| err.into_inner());
        withheld(negative.get(node), url, now)
    }

    /// How the dial of `node` to `url` that ended at `at` went. A dial that
    /// did not answer is kept for `life`, one probe interval and at most
    /// [`KEPT_MAX`]; anything else, a refusal included (a millisecond, and
    /// stale the moment the node restarts), forgets what was kept for the
    /// node.
    pub(crate) fn settled(
        &self,
        node: &str,
        url: &str,
        failure: Option<&anyhow::Error>,
        at: std::time::Instant,
        life: Duration,
    ) {
        let mut negative = self.negative.lock().unwrap_or_else(|err| err.into_inner());
        if failure.is_some_and(unanswered) {
            negative.insert(
                node.to_string(),
                Negative {
                    url: url.to_string(),
                    until: at + life.min(KEPT_MAX),
                },
            );
        } else {
            negative.remove(node);
        }
    }
}

/// The live write socket's class in a [`DialGate`].
const LIVE: &str = "live";
/// The monitor's probe socket's class. The probe keeps no failure: its own
/// connect bound decides a miss, and its state machine counts them.
const PROBE: &str = "probe";

/// The node's live write socket, dialed once at a time per node
/// (scale-audit L8). `fresh` is a send that wants the copy's real answer (a
/// resend of the refusal ladder, a catch-up's replay): it is never answered by
/// the failure kept for the node, it dials. A first send is: the entries
/// queued behind a dial that did not answer fail at once instead of one dial
/// each.
pub async fn cached(
    map: &Mutex<HashMap<String, Arc<Conn>>>,
    node_id: &str,
    url: &str,
    config: &Config,
    dials: &std::sync::atomic::AtomicU64,
    gate: &DialGate,
    fresh: bool,
) -> anyhow::Result<Arc<Conn>> {
    {
        let guard = map.lock().await;
        if let Some(conn) = guard.get(node_id) {
            if conn.url == url {
                return Ok(Arc::clone(conn));
            }
        }
    }
    // One dial at a time per node (scale-audit L8): whoever holds the lock
    // dials, or hands back the failure kept from the last one.
    let _one = gate.lock(LIVE, node_id).await;
    {
        let guard = map.lock().await;
        if let Some(conn) = guard.get(node_id) {
            if conn.url == url {
                return Ok(Arc::clone(conn));
            }
        }
    }
    if !fresh && gate.withheld(node_id, url, std::time::Instant::now()) {
        return Err(kept_error(node_id));
    }
    let dialed = dial_conn(url, config, dials).await;
    gate.settled(
        node_id,
        url,
        dialed.as_ref().err(),
        std::time::Instant::now(),
        config.probe,
    );
    let conn = dialed?;
    let mut guard = map.lock().await;
    if let Some(existing) = guard.get(node_id) {
        if existing.url == url {
            return Ok(Arc::clone(existing));
        }
    }
    guard.insert(node_id.to_string(), Arc::clone(&conn));
    Ok(conn)
}

/// [`cached`] for the node's read-only socket of `namespace` (scale-audit M18):
/// the monitor's probe socket. A socket cached for another namespace, or for
/// another URL, is replaced. One dial at a time; no failure kept, the probe's
/// own connect bound decides a miss.
pub(crate) async fn cached_reader(
    map: &Mutex<HashMap<String, Arc<Conn>>>,
    node_id: &str,
    namespace: &str,
    url: &str,
    config: &Config,
    dials: &std::sync::atomic::AtomicU64,
    gate: &DialGate,
) -> anyhow::Result<Arc<Conn>> {
    {
        let guard = map.lock().await;
        if let Some(conn) = guard.get(node_id) {
            if conn.url == url && conn.namespace.as_deref() == Some(namespace) {
                return Ok(Arc::clone(conn));
            }
        }
    }
    let _one = gate.lock(PROBE, node_id).await;
    {
        let guard = map.lock().await;
        if let Some(conn) = guard.get(node_id) {
            if conn.url == url && conn.namespace.as_deref() == Some(namespace) {
                return Ok(Arc::clone(conn));
            }
        }
    }
    let conn = dial_conn_as(url, config, Signin::Reader { namespace }, dials).await?;
    map.lock()
        .await
        .insert(node_id.to_string(), Arc::clone(&conn));
    Ok(conn)
}

fn quoted(name: &str) -> anyhow::Result<String> {
    crate::guard::quote_ident(name)
}

/// Queries this process has sent to one database. Fault tests use it to show
/// a repair did not read another shard.
#[cfg(feature = "fault")]
fn db_map() -> &'static std::sync::Mutex<HashMap<String, u64>> {
    static DB_MAP: std::sync::OnceLock<std::sync::Mutex<HashMap<String, u64>>> =
        std::sync::OnceLock::new();
    DB_MAP.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

#[cfg(feature = "fault")]
fn note_db(database: &str) {
    let mut map = db_map().lock().unwrap_or_else(|err| err.into_inner());
    *map.entry(database.to_string()).or_insert(0) += 1;
}

#[cfg(feature = "fault")]
pub fn db_reads(database: &str) -> u64 {
    db_map()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get(database)
        .copied()
        .unwrap_or(0)
}

/// `value` as a SurrealQL string literal. A single-quoted string escapes a
/// backslash and a quote with a backslash; doubling a quote is a parse error
/// in 2.x, so a password carrying `\` must not be quoted that way (M2's rule
/// for operator strings, applied to the reader's and to the import password
/// of the snapshot's `DEFINE USER`, scale-audit M2F).
pub(crate) fn string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            _ => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// The read-only user of this namespace (scale-audit M18): the router's and
/// the monitor's sign-in, with the `SURREAL_READER_*` pair of the process
/// that first ensures the namespace on a node. `IF NOT EXISTS`, like the rest
/// of `ensure`: it writes once, and two ensures that overlap on one node
/// never conflict on it (a definition that rewrites the user failed a claim
/// that way). A changed pair needs the user removed on each node first.
/// `Viewer` reads every table; a write on its sockets is refused by the
/// engine (`DEFINE`, `REMOVE` with an error, data writes by changing nothing).
fn reader_definition(user: &str, pass: &str) -> anyhow::Result<String> {
    let user = quoted(user)?;
    let pass = string_literal(pass);
    Ok(format!(
        "DEFINE USER IF NOT EXISTS {user} ON NAMESPACE PASSWORD {pass} ROLES VIEWER;"
    ))
}

pub async fn ensure(conn: &Conn, namespace: &str, database: &str) -> anyhow::Result<()> {
    let ns = quoted(namespace)?;
    let db = quoted(database)?;
    let reader = reader_definition(&conn.reader.0, &conn.reader.1)?;
    let sql = format!(
        r#"
DEFINE NAMESPACE IF NOT EXISTS {ns};
USE NS {ns};
{reader}
DEFINE DATABASE IF NOT EXISTS {db};
USE NS {ns} DB {db};
DEFINE TABLE IF NOT EXISTS _repl SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS fence ON _repl TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS applied_lsn ON _repl TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS applied_fence ON _repl TYPE int DEFAULT 0;
DEFINE TABLE IF NOT EXISTS _repl_log SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS fence ON _repl_log TYPE int;
DEFINE FIELD IF NOT EXISTS tag ON _repl_log TYPE string;
DEFINE FIELD IF NOT EXISTS body ON _repl_log FLEXIBLE TYPE object;
DEFINE FIELD IF NOT EXISTS digest ON _repl_log TYPE string DEFAULT '';
DEFINE FIELD IF NOT EXISTS at ON _repl_log TYPE datetime;
UPSERT _repl:state SET fence = fence ?? 0, applied_lsn = applied_lsn ?? 0, applied_fence = applied_fence ?? 0;
"#
    );
    let _gate = conn.gate.lock().await;
    conn.db
        .query(sql)
        .await
        .context("ensure schema")?
        .check()
        .context("ensure schema failed")?;
    Ok(())
}

/// Statements of `body` on this database, with its parameters bound. No log
/// row and no fence check: a shard refill writes the projection, then sets
/// `_repl:state` itself.
pub async fn run_body(
    conn: &Conn,
    namespace: &str,
    database: &str,
    body: &crate::body::Body,
) -> anyhow::Result<()> {
    body.check()?;
    #[cfg(feature = "fault")]
    note_db(database);
    let sql = format!(
        "USE NS {} DB {}; {}",
        quoted(namespace)?,
        quoted(database)?,
        body.sql_text()
    );
    let _gate = conn.gate.lock().await;
    let mut query = conn.db.query(sql);
    for (key, value) in body.params() {
        query = query.bind((key.clone(), value.clone()));
    }
    query
        .await
        .context("refill body")?
        .check()
        .context("refill body failed")?;
    Ok(())
}

/// Guarded write against one copy, for the crate's test-only `apply` (review
/// L9). The writer goes through `apply_past_the_gate` instead.
#[cfg(feature = "fault")]
pub async fn apply(
    conn: &Conn,
    namespace: &str,
    database: &str,
    entry: &Entry,
    writer_fence: i64,
) -> Result<ApplyReply, SendError> {
    apply_past_the_gate(conn, namespace, database, entry, writer_fence, None, None).await
}

/// `apply`, raising `sent` once the request is handed to the socket. A send
/// that fails or is abandoned before that wrote nothing to the copy; one
/// that fails after it has an unknown outcome. When `timeout` is `Some`, it
/// starts after `conn.gate` is acquired so queuing behind another entry on the
/// same node does not consume the send budget (H10).
///
/// Everything that depends on the entry alone is built once per entry, not
/// once per copy: the rule's verdict, the rendered statements and the digest
/// are cached on the body (`Body::check`, `sql_text`, `digest_text`), and the
/// log row's `body` is derived on the server from the parameters the body's
/// own statements bind (`script`), so the request carries each parameter
/// once (scale-audit M13).
pub(crate) async fn apply_past_the_gate(
    conn: &Conn,
    namespace: &str,
    database: &str,
    entry: &Entry,
    writer_fence: i64,
    sent: Option<&std::sync::atomic::AtomicBool>,
    timeout: Option<Duration>,
) -> Result<ApplyReply, SendError> {
    entry.body.check().map_err(SendError::Body)?;
    if entry.tag == "define" {
        crate::body::accept_define_sql(entry.body.sql_text()).map_err(SendError::Body)?;
    }
    let sql = script(namespace, database, entry).map_err(SendError::Body)?;
    let _gate = conn.gate.lock().await;
    let mut query = conn
        .db
        .query(sql)
        .bind(("lsn", entry.lsn))
        .bind(("prev", entry.prev))
        .bind(("prev_fence", entry.prev_fence))
        .bind(("fence", entry.fence))
        .bind(("wfence", writer_fence))
        .bind(("tag", entry.tag.clone()))
        .bind(("at", entry.at.clone()))
        .bind(("logstmts", entry.body.statements_value()))
        .bind(("digest", entry.body.digest_text().to_string()));
    for (key, value) in entry.body.params() {
        query = query.bind((key.clone(), value.clone()));
    }
    if let Some(sent) = sent {
        sent.store(true, std::sync::atomic::Ordering::Release);
    }
    let response = match timeout {
        Some(limit) => match tokio::time::timeout(limit, query).await {
            Ok(res) => res,
            Err(_) => return Err(SendError::Transport(anyhow::anyhow!("timed out"))),
        },
        None => query.await,
    };
    match response {
        Ok(mut response) => parse_reply(&mut response),
        Err(err) => Err(SendError::from(err)),
    }
}

fn gap_at(status: &ApplyStatus) -> i64 {
    match status {
        ApplyStatus::Gap { at } => *at,
        _ => 0,
    }
}

/// Only errors raised before the first body statement can be guard replies;
/// anything at or after [`FIRST_BODY_STATEMENT`] is a body error (review M5).
fn classify_statement_error(index: usize, text: &str) -> Option<ApplyStatus> {
    if index < FIRST_BODY_STATEMENT {
        classify(text)
    } else {
        None
    }
}

// The reply a guarded write got on this thread, measured as the text of
// every result, in bytes, before anything is skipped: what the copy sent
// back. Fault builds only (scale-audit M13). Per thread, like
// `body::accept_sql_calls`: a single-threaded test runtime keeps every send
// of its writer on the test's own thread.
#[cfg(feature = "fault")]
thread_local! {
    static REPLY_TEXT_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static REPLY_RESULTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "fault")]
pub(crate) fn reply_text_bytes() -> u64 {
    REPLY_TEXT_BYTES.with(|bytes| bytes.get())
}

#[cfg(feature = "fault")]
pub(crate) fn reply_results() -> u64 {
    REPLY_RESULTS.with(|results| results.get())
}

fn parse_reply(response: &mut surrealdb::Response) -> Result<ApplyReply, SendError> {
    let mut fallback = String::new();
    let mut real_err: Option<surrealdb::Error> = None;
    let mut missed = 0_u32;
    #[cfg(feature = "fault")]
    REPLY_RESULTS.with(|results| results.set(results.get() + response.num_statements() as u64));
    for index in 0usize..4096 {
        match response.take::<surrealdb::Value>(index) {
            Ok(value) => {
                missed = 0;
                #[cfg(feature = "fault")]
                REPLY_TEXT_BYTES
                    .with(|bytes| bytes.set(bytes.get() + value.to_string().len() as u64));
                // `NONE` is every `LET`'s and `IF`'s answer, an empty array
                // is what a write ending in `RETURN NONE` answers, and an
                // array is never a reply: none of them is formatted
                // (scale-audit M13). Only the guard's `RETURN` objects do.
                if matches!(
                    value.into_inner_ref(),
                    surrealdb::sql::Value::None | surrealdb::sql::Value::Array(_)
                ) {
                    continue;
                }
                let text = value.to_string();
                if let Some(reply) = reply_from_text(&text) {
                    return Ok(reply);
                }
            }
            Err(err) => {
                let text = error_text(&err);
                if text.contains("Query index") || text.contains("out of bounds") {
                    break;
                }
                if text.contains("not executed") {
                    continue;
                }
                if let Some(status) = classify_statement_error(index, &err.to_string()) {
                    return Ok(ApplyReply {
                        applied_lsn: gap_at(&status),
                        applied_fence: 0,
                        status,
                    });
                }
                missed = missed.saturating_add(1);
                if real_err.is_none() && missed < 4 {
                    fallback = text;
                    real_err = Some(err);
                }
                if missed >= 4 {
                    break;
                }
            }
        }
    }
    if let Some(err) = real_err {
        return Err(SendError::from(err));
    }
    Err(SendError::Body(anyhow::anyhow!(
        "guarded write returned no status: {fallback}"
    )))
}

fn error_text(err: &impl std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push(' ');
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn reply_from_text(text: &str) -> Option<ApplyReply> {
    let status = status_word(text)?;
    Some(ApplyReply {
        status: if status == "already" {
            ApplyStatus::Already
        } else {
            ApplyStatus::Ok
        },
        applied_lsn: field_i64(text, "applied_lsn").unwrap_or(0),
        applied_fence: field_i64(text, "applied_fence").unwrap_or(0),
    })
}

/// The status in a reply's text. The text comes from the guard's own script,
/// whose key is `status`, so the key is found as written and nothing is
/// lowercased but the word (scale-audit M13).
fn status_word(text: &str) -> Option<&'static str> {
    let at = text.find("status")?;
    let rest = text[at + "status".len()..].trim_start_matches([':', ' ', '"', '\'', '=']);
    let starts = |word: &str| {
        rest.get(..word.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(word))
    };
    if starts("already") {
        Some("already")
    } else if starts("ok") {
        Some("ok")
    } else {
        None
    }
}

pub async fn log_ids(
    conn: &Conn,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<i64>> {
    let sql = format!(
        "USE NS {} DB {}; SELECT id FROM _repl_log:{from}..={to};",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn.db.query(sql).await.context("log range")?;
    Ok(record_ids(&response_text(&mut response)))
}

/// `(lsn, bytes)` of each `_repl_log` row from `from` through `to`, in lsn
/// order. `bytes` is the length of the body's string form; a row that stores
/// no body counts 0. No body crosses the socket: a catch-up sizes its page
/// before it reads any body (review H13). A statement error is `Err`, never an
/// empty range.
pub async fn log_sizes(
    conn: &Conn,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<Vec<(i64, u64)>> {
    #[cfg(feature = "fault")]
    note_db(database);
    let sql = format!(
        "USE NS {} DB {}; SELECT <string> id AS id, string::len(<string> body) AS bytes FROM _repl_log:{from}..={to};",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn
        .db
        .query(sql)
        .await
        .map_err(SendError::from)
        .map_err(anyhow::Error::from)
        .context("log sizes")?
        .check()
        .map_err(SendError::from)
        .map_err(anyhow::Error::from)
        .context("log sizes failed")?;
    for index in 0usize..16 {
        let Ok(value) = response.take::<surrealdb::Value>(index) else {
            continue;
        };
        if value == surrealdb::Value::default() {
            continue;
        }
        let json = match surrealdb::value::from_value::<serde_json::Value>(value.clone()) {
            Ok(json) => json,
            Err(_) => {
                let text = value.to_string();
                if text == "NONE" || text.is_empty() {
                    continue;
                }
                surreal_display_json(&text)
                    .ok_or_else(|| anyhow::anyhow!("log sizes did not convert to JSON"))?
            }
        };
        return Ok(sizes_from_rows(&json));
    }
    Ok(Vec::new())
}

fn sizes_from_rows(value: &serde_json::Value) -> Vec<(i64, u64)> {
    let rows: Vec<&serde_json::Value> = match value {
        serde_json::Value::Array(rows) => rows.iter().collect(),
        serde_json::Value::Object(_) => vec![value],
        _ => return Vec::new(),
    };
    let mut sizes = Vec::new();
    for row in rows {
        let Some(lsn) = fence_row_lsn(row.get("id")) else {
            continue;
        };
        // A refill checkpoint (`base`) stores no body to size.
        let bytes = fence_row_i64(row.get("bytes")).unwrap_or(0);
        sizes.push((lsn, bytes.max(0) as u64));
    }
    sizes.sort_by_key(|(lsn, _)| *lsn);
    sizes
}

pub async fn explain_log(
    conn: &Conn,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<String> {
    let sql = format!(
        "USE NS {} DB {}; SELECT * FROM _repl_log:{from}..={to} EXPLAIN;",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn.db.query(sql).await.context("explain")?;
    Ok(response_text(&mut response))
}

pub async fn state_of(conn: &Conn, namespace: &str, database: &str) -> anyhow::Result<(i64, i64)> {
    let row = repl_state(conn, namespace, database).await?;
    Ok((row.0, row.1))
}

/// `(applied_lsn, applied_fence, fence)` from `_repl:state`. A database that
/// does not exist yet, or a state row that was never written, is `(0, 0, 0)`.
pub async fn repl_state(
    conn: &Conn,
    namespace: &str,
    database: &str,
) -> anyhow::Result<(i64, i64, i64)> {
    Ok(repl_state_row(conn, namespace, database)
        .await?
        .unwrap_or((0, 0, 0)))
}

/// `None` when `_repl:state` has no row, or the namespace/database does not
/// exist yet. A zero position that was stored is `Some`, so a claim can tell
/// "nothing here yet" from "applied 0". A statement error is `Err`, not an
/// empty copy.
pub async fn repl_state_row(
    conn: &Conn,
    namespace: &str,
    database: &str,
) -> anyhow::Result<Option<(i64, i64, i64)>> {
    #[cfg(feature = "fault")]
    note_db(database);
    let sql = format!(
        "USE NS {} DB {}; SELECT applied_lsn, applied_fence, fence FROM ONLY _repl:state;",
        quoted(namespace)?,
        quoted(database)?
    );
    #[cfg(feature = "fault")]
    while conn.block_state.load(Ordering::Relaxed) {
        conn.block_hits.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    #[cfg(feature = "fault")]
    let sql = if conn.hold_state.load(Ordering::Relaxed)
        || conn.fail_state.swap(false, Ordering::Relaxed)
    {
        format!("{sql} THROW \"state-fail\";")
    } else {
        sql
    };
    let _gate = conn.gate.lock().await;
    let response = conn.db.query(sql).await.context("read state")?;
    match response.check() {
        Ok(mut response) => {
            let text = response_text(&mut response);
            if text.trim().is_empty() {
                return Ok(None);
            }
            Ok(Some((
                field_i64(&text, "applied_lsn").unwrap_or(0),
                field_i64(&text, "applied_fence").unwrap_or(0),
                field_i64_word(&text, "fence").unwrap_or(0),
            )))
        }
        Err(err) => {
            let err = anyhow::Error::from(err).context("read state failed");
            if missing_ns_or_db(&err) {
                Ok(None)
            } else {
                Err(err)
            }
        }
    }
}

/// Like [`repl_state_row`], but bounds the query itself to `budget` after
/// `conn.gate` is acquired, so waiting on the gate does not consume the claim
/// read's 400 ms budget (H10). Returns `None` on timeout.
pub(crate) async fn repl_state_row_bounded(
    conn: &Conn,
    namespace: &str,
    database: &str,
    budget: Duration,
) -> Option<anyhow::Result<Option<(i64, i64, i64)>>> {
    #[cfg(feature = "fault")]
    note_db(database);
    let (ns, db) = match (quoted(namespace), quoted(database)) {
        (Ok(ns), Ok(db)) => (ns, db),
        (Err(err), _) | (_, Err(err)) => return Some(Err(err)),
    };
    let sql = format!(
        "USE NS {ns} DB {db}; SELECT applied_lsn, applied_fence, fence FROM ONLY _repl:state;"
    );
    #[cfg(feature = "fault")]
    {
        let waited = tokio::time::timeout(budget, async {
            while conn.block_state.load(Ordering::Relaxed) {
                conn.block_hits.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        if waited.is_err() {
            return None;
        }
    }
    #[cfg(feature = "fault")]
    let sql = if conn.hold_state.load(Ordering::Relaxed)
        || conn.fail_state.swap(false, Ordering::Relaxed)
    {
        format!("{sql} THROW \"state-fail\";")
    } else {
        sql
    };
    let _gate = conn.gate.lock().await;
    let response = match tokio::time::timeout(budget, conn.db.query(sql)).await {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => return Some(Err(anyhow::Error::from(err).context("read state"))),
        Err(_) => return None,
    };
    Some(match response.check() {
        Ok(mut response) => {
            let text = response_text(&mut response);
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some((
                    field_i64(&text, "applied_lsn").unwrap_or(0),
                    field_i64(&text, "applied_fence").unwrap_or(0),
                    field_i64_word(&text, "fence").unwrap_or(0),
                )))
            }
        }
        Err(err) => {
            let err = anyhow::Error::from(err).context("read state failed");
            if missing_ns_or_db(&err) {
                Ok(None)
            } else {
                Err(err)
            }
        }
    })
}

/// A missing namespace or database is not a failed copy; it has no row yet.
fn missing_ns_or_db(err: &anyhow::Error) -> bool {
    format!("{err:#}").contains("does not exist")
}

/// The next `_repl:state` read on this connection throws once.
#[cfg(feature = "fault")]
pub fn fail_next_state(conn: &Conn) {
    conn.fail_state.store(true, Ordering::Relaxed);
}

/// Hold or release `_repl:state` failures on this connection.
#[cfg(feature = "fault")]
pub fn hold_state(conn: &Conn, hold: bool) {
    conn.hold_state.store(hold, Ordering::Relaxed);
}

/// Hold or release a wait at the start of every `_repl:state` read.
#[cfg(feature = "fault")]
pub fn block_state(conn: &Conn, block: bool) {
    conn.block_state.store(block, Ordering::Relaxed);
}

/// How many `_repl:state` reads have waited on `block_state`.
#[cfg(feature = "fault")]
pub fn block_state_hits(conn: &Conn) -> u64 {
    conn.block_hits.load(Ordering::Relaxed)
}

/// Store `fence` on `_repl:state` without moving `applied_lsn`. A copy whose
/// position changed does not match the `WHERE`, so the caller re-reads it.
/// Bounds the query itself to `budget` after `conn.gate` is acquired (H10).
pub(crate) async fn advance_fence_bounded(
    conn: &Conn,
    namespace: &str,
    database: &str,
    fence: i64,
    seen: i64,
    budget: Duration,
) -> Option<anyhow::Result<()>> {
    let (ns, db) = match (quoted(namespace), quoted(database)) {
        (Ok(ns), Ok(db)) => (ns, db),
        (Err(err), _) | (_, Err(err)) => return Some(Err(err)),
    };
    let sql = format!(
        "USE NS {ns} DB {db}; UPDATE _repl:state SET fence = {fence} WHERE applied_lsn = {seen} AND fence < {fence};"
    );
    let _gate = conn.gate.lock().await;
    let response = match tokio::time::timeout(budget, conn.db.query(sql)).await {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => return Some(Err(anyhow::Error::from(err).context("store fence"))),
        Err(_) => return None,
    };
    Some(response.check().context("store fence failed").map(|_| ()))
}

/// `(lsn, fence)` of `_repl_log` from `from` through `to`, one range read.
/// A statement error is `Err`. A missing row is absent from the map.
pub async fn log_fences(
    conn: &Conn,
    namespace: &str,
    database: &str,
    from: i64,
    to: i64,
) -> anyhow::Result<BTreeMap<i64, i64>> {
    let sql = format!(
        "USE NS {} DB {}; SELECT id, fence FROM _repl_log:{from}..={to};",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn
        .db
        .query(sql)
        .await
        .context("log fences")?
        .check()
        .context("log fences failed")?;
    for index in 0usize..16 {
        let Ok(value) = response.take::<surrealdb::Value>(index) else {
            continue;
        };
        let text = value.to_string();
        if text == "NONE" || text.is_empty() {
            continue;
        }
        let json =
            if let Ok(json) = surrealdb::value::from_value::<serde_json::Value>(value.clone()) {
                json
            } else if let Some(parsed) = surreal_display_json(&text) {
                parsed
            } else {
                anyhow::bail!("log fences: {text}");
            };
        return Ok(fences_from_rows(&json));
    }
    Ok(BTreeMap::new())
}

fn fences_from_rows(value: &serde_json::Value) -> BTreeMap<i64, i64> {
    let rows: Vec<&serde_json::Value> = match value {
        serde_json::Value::Array(rows) => rows.iter().collect(),
        serde_json::Value::Object(_) => vec![value],
        _ => return BTreeMap::new(),
    };
    let mut out = BTreeMap::new();
    for row in rows {
        let Some(lsn) = fence_row_lsn(row.get("id")) else {
            continue;
        };
        let Some(fence) = fence_row_i64(row.get("fence")) else {
            continue;
        };
        out.insert(lsn, fence);
    }
    out
}

pub(crate) fn log_row_lsn(id: Option<&serde_json::Value>) -> Option<i64> {
    fence_row_lsn(id)
}

fn fence_row_lsn(id: Option<&serde_json::Value>) -> Option<i64> {
    let id = id?;
    if let Some(n) = id.as_i64() {
        return Some(n);
    }
    if let Some(text) = id.as_str() {
        let num = text.rsplit(':').next().unwrap_or("");
        let num = num.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
        return num.parse().ok();
    }
    fence_row_i64(id.get("id")).or_else(|| fence_row_i64(id.get("Number")))
}

fn fence_row_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    match value? {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(text) => text.parse().ok(),
        other => fence_row_lsn(Some(other)),
    }
}

/// Like `query_json`, but a leading `LET` does not hide the `SELECT`.
pub async fn query_json_last(
    conn: &Conn,
    namespace: &str,
    database: &str,
    sql: &str,
) -> anyhow::Result<serde_json::Value> {
    let script = format!(
        "USE NS {} DB {}; {sql}",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn
        .db
        .query(script)
        .await
        .map_err(SendError::from)
        .map_err(anyhow::Error::from)
        .with_context(|| format!("query {}", sql_summary(sql)))?;
    let mut last = None;
    let mut failed: Option<(SendError, String)> = None;
    for index in 0usize..16 {
        match response.take::<surrealdb::Value>(index) {
            Ok(value) => {
                // `NONE` is every `LET`'s and `IF`'s answer: read off the
                // value, not formatted (scale-audit M13, L12).
                if matches!(value.into_inner_ref(), surrealdb::sql::Value::None) {
                    continue;
                }
                let json = match result_to_json(value, true) {
                    Ok(json) => json,
                    Err(err) => {
                        let text = format!("{err:#}");
                        failed = Some((SendError::Body(err), text));
                        continue;
                    }
                };
                if json.is_array() {
                    last = Some(json);
                } else if last.as_ref().is_none_or(|kept| !kept.is_array()) {
                    last = Some(json);
                }
            }
            Err(err) => {
                let text = error_text(&err);
                if text.contains("Query index") || text.contains("out of bounds") {
                    break;
                }
                if text.contains("not executed") {
                    continue;
                }
                failed = Some((SendError::from(err), text));
            }
        }
    }
    if let Some((err, text)) = failed {
        if text.to_ascii_lowercase().contains("behind")
            || last.as_ref().is_none_or(|kept| !kept.is_array())
        {
            return Err(anyhow::Error::from(err));
        }
    }
    Ok(last.unwrap_or(serde_json::Value::Null))
}

pub async fn query_json(
    conn: &Conn,
    namespace: &str,
    database: &str,
    sql: &str,
) -> anyhow::Result<serde_json::Value> {
    query_json_with(conn, namespace, database, sql, true).await
}

/// `query_json` for rows that carry a logged body (`_repl_log`, `_layout_commit`,
/// `_layout_item`). No `Display` fallback: Surreal's `Display` is not a
/// serialization, and a body rebuilt from that text is not the stored body.
/// A reply `from_value` cannot convert is an error (review H3). The statement
/// selects the id as a string (`<string> id AS id`): a record id does not
/// convert.
pub async fn query_logged(
    conn: &Conn,
    namespace: &str,
    database: &str,
    sql: &str,
) -> anyhow::Result<serde_json::Value> {
    query_json_with(conn, namespace, database, sql, false).await
}

async fn query_json_with(
    conn: &Conn,
    namespace: &str,
    database: &str,
    sql: &str,
    display_fallback: bool,
) -> anyhow::Result<serde_json::Value> {
    #[cfg(feature = "fault")]
    note_db(database);
    let script = format!(
        "USE NS {} DB {}; {sql}",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn
        .db
        .query(script)
        .await
        .map_err(SendError::from)
        .map_err(anyhow::Error::from)
        .with_context(|| format!("query {}", sql_summary(sql)))?;
    for index in 0usize..16 {
        let Ok(value) = response.take::<surrealdb::Value>(index) else {
            continue;
        };
        // `NONE` is read off the value, before the whole result is formatted
        // (scale-audit M13; the result-set copies are L12's).
        if matches!(value.into_inner_ref(), surrealdb::sql::Value::None) {
            continue;
        }
        return result_to_json(value, display_fallback);
    }
    Ok(serde_json::Value::Null)
}

// The result sets copied on this thread on their way to JSON: a `Display`
// text built, a value cloned for the conversion (scale-audit L12). Fault
// builds only, per thread like `body::accept_sql_calls`.
#[cfg(feature = "fault")]
thread_local! {
    static RESULT_COPIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count one copy of a result set (scale-audit L12). Nothing in a build
/// without `fault`.
#[inline]
pub(crate) fn note_result_copy() {
    #[cfg(feature = "fault")]
    RESULT_COPIES.with(|copies| copies.set(copies.get() + 1));
}

/// The result sets copied on this thread so far (fault builds; the tests
/// are its only readers).
#[cfg(feature = "fault")]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn result_copies() -> u64 {
    RESULT_COPIES.with(|copies| copies.get())
}

/// One result as JSON, taken by value (scale-audit L12). A reply
/// `from_value` cannot convert is an error without the fallback, and its
/// `Display` text parsed with it (review H3). The conversion consumes the
/// value, so a reply that will not convert is formatted first when the
/// fallback may be wanted; a reply that converts is neither formatted nor
/// cloned.
fn result_to_json(
    value: surrealdb::Value,
    display_fallback: bool,
) -> anyhow::Result<serde_json::Value> {
    let text = (display_fallback && !converts_to_json(value.into_inner_ref())).then(|| {
        note_result_copy();
        value.to_string()
    });
    match surrealdb::value::from_value::<serde_json::Value>(value) {
        Ok(json) => Ok(json),
        Err(_) if !display_fallback => {
            anyhow::bail!("rows that carry a logged body do not convert to JSON")
        }
        Err(_) => match text {
            Some(text) => {
                Ok(surreal_display_json(&text).unwrap_or(serde_json::Value::String(text)))
            }
            // `converts_to_json` lists only kinds that convert (pinned by
            // `the_kinds_from_value_refuses_are_not_listed`): a SurrealDB
            // change, not a reply.
            None => anyhow::bail!("a result of kinds that convert did not convert to JSON"),
        },
    }
}

/// Whether `from_value` takes `value` to JSON, read off its kinds without
/// copying it (scale-audit L12). The plain data a `SELECT` answers with —
/// numbers, strings, durations, datetimes, arrays and objects of them —
/// converts; a record id, a uuid, a geometry, bytes and every other kind is
/// refused. Only kinds verified to convert are listed, so a `true` never
/// meets a refusal; the one kind found to convert without being listed
/// (`Table`) costs one format and still converts.
fn converts_to_json(value: &surrealdb::sql::Value) -> bool {
    use surrealdb::sql::Value;
    match value {
        Value::None
        | Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Strand(_)
        | Value::Duration(_)
        | Value::Datetime(_) => true,
        Value::Array(values) => values.iter().all(converts_to_json),
        Value::Object(object) => object.values().all(converts_to_json),
        _ => false,
    }
}

/// Surreal's `Display` is not JSON: `{ id: row:1, n: 1 }`. Record ids become strings.
pub(crate) fn surreal_display_json(text: &str) -> Option<serde_json::Value> {
    let mut parser = Disp { s: text, i: 0 };
    let value = parser.parse_value()?;
    parser.skip();
    if parser.i != parser.s.len() {
        return None;
    }
    Some(value)
}

struct Disp<'a> {
    s: &'a str,
    i: usize,
}

impl Disp<'_> {
    fn skip(&mut self) {
        while let Some(c) = self.rest().chars().next() {
            if !c.is_whitespace() {
                break;
            }
            self.i += c.len_utf8();
        }
    }

    fn rest(&self) -> &str {
        &self.s[self.i..]
    }

    fn peek(&mut self) -> Option<char> {
        self.skip();
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.rest().chars().next()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, want: char) -> bool {
        if self.peek() == Some(want) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_value(&mut self) -> Option<serde_json::Value> {
        match self.peek()? {
            '{' => self.parse_object(),
            '[' => self.parse_array(),
            '"' => self.parse_string('"').map(serde_json::Value::String),
            '\'' => self.parse_string('\'').map(serde_json::Value::String),
            '-' | '0'..='9' => self.parse_number(),
            _ => self.parse_word(),
        }
    }

    fn parse_object(&mut self) -> Option<serde_json::Value> {
        if !self.eat('{') {
            return None;
        }
        let mut map = serde_json::Map::new();
        loop {
            if self.eat('}') {
                break;
            }
            let key = if matches!(self.peek(), Some('"' | '\'')) {
                let quote = self.peek()?;
                self.parse_string(quote)?
            } else {
                self.ident()?
            };
            if !self.eat(':') {
                return None;
            }
            let value = self.parse_value()?;
            map.insert(key, value);
            if self.eat(',') {
                continue;
            }
            if !self.eat('}') {
                return None;
            }
            break;
        }
        Some(serde_json::Value::Object(map))
    }

    fn parse_array(&mut self) -> Option<serde_json::Value> {
        if !self.eat('[') {
            return None;
        }
        let mut items = Vec::new();
        loop {
            if self.eat(']') {
                break;
            }
            items.push(self.parse_value()?);
            if self.eat(',') {
                continue;
            }
            if !self.eat(']') {
                return None;
            }
            break;
        }
        Some(serde_json::Value::Array(items))
    }

    fn parse_string(&mut self, quote: char) -> Option<String> {
        if !self.eat(quote) {
            return None;
        }
        let mut out = String::new();
        loop {
            let c = self.bump()?;
            if c == quote {
                break;
            }
            if c == '\\' {
                match self.bump()? {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            } else {
                out.push(c);
            }
        }
        Some(out)
    }

    fn parse_number(&mut self) -> Option<serde_json::Value> {
        self.skip();
        let start = self.i;
        if self.rest().starts_with('-') {
            self.i += 1;
        }
        let digits = self
            .rest()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        self.i += digits;
        if self.rest().starts_with('.') {
            let frac = self.rest()[1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .count();
            if frac > 0 {
                self.i += 1 + frac;
            }
        }
        let text = &self.s[start..self.i];
        let number = if let Ok(n) = text.parse::<i64>() {
            serde_json::Number::from(n)
        } else {
            serde_json::Number::from_f64(text.parse().ok()?)?
        };
        Some(serde_json::Value::Number(number))
    }

    fn parse_word(&mut self) -> Option<serde_json::Value> {
        let word = self.ident()?;
        match word.as_str() {
            "true" => return Some(serde_json::Value::Bool(true)),
            "false" => return Some(serde_json::Value::Bool(false)),
            "none" | "null" | "NONE" | "NULL" => return Some(serde_json::Value::Null),
            _ => {}
        }
        if matches!(word.as_str(), "d" | "u") && matches!(self.peek(), Some('\'' | '"')) {
            let quote = self.peek()?;
            return self.parse_string(quote).map(serde_json::Value::String);
        }
        if self.peek() == Some(':') {
            self.bump();
            let id = self.record_key()?;
            return Some(serde_json::Value::String(format!("{word}:{id}")));
        }
        Some(serde_json::Value::String(word))
    }

    fn record_key(&mut self) -> Option<String> {
        match self.peek()? {
            '"' => self.parse_string('"'),
            '\'' => self.parse_string('\''),
            '⟨' => {
                self.bump();
                let start = self.i;
                while self.rest().chars().next()? != '⟩' {
                    self.bump();
                }
                let key = self.s[start..self.i].to_string();
                self.bump();
                Some(key)
            }
            '-' | '0'..='9' => match self.parse_number()? {
                serde_json::Value::Number(n) => Some(n.to_string()),
                _ => None,
            },
            _ => self.ident(),
        }
    }

    fn ident(&mut self) -> Option<String> {
        self.skip();
        let mut out = String::new();
        while let Some(c) = self.rest().chars().next() {
            if c.is_ascii_alphanumeric() || c == '_' {
                out.push(c);
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }
}

/// First SQL keyword and byte length for error context, without echoing
/// statement text or literals (review L7).
fn sql_summary(sql: &str) -> String {
    let trimmed = sql.trim_start();
    let keyword: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphabetic() || *c == '_')
        .collect();
    let keyword = if keyword.is_empty() {
        if trimmed.is_empty() {
            "<empty>"
        } else {
            "<unknown>"
        }
    } else {
        keyword.as_str()
    };
    format!("{keyword} ({} bytes)", sql.len())
}

/// Run a script that already names its namespace. Used to remove a database.
pub async fn exec(conn: &Conn, sql: &str) -> anyhow::Result<String> {
    let _gate = conn.gate.lock().await;
    let mut response = conn
        .db
        .query(sql)
        .await
        .with_context(|| format!("script {}", sql_summary(sql)))?;
    Ok(response_text(&mut response))
}

pub async fn raw(
    conn: &Conn,
    namespace: &str,
    database: &str,
    sql: &str,
) -> anyhow::Result<String> {
    #[cfg(feature = "fault")]
    note_db(database);
    let script = format!(
        "USE NS {} DB {}; {sql}",
        quoted(namespace)?,
        quoted(database)?
    );
    let _gate = conn.gate.lock().await;
    let mut response = conn
        .db
        .query(script)
        .await
        .with_context(|| format!("raw {namespace} {database}: {}", sql_summary(sql)))?
        .check()
        .with_context(|| format!("raw {namespace} {database}: {}", sql_summary(sql)))?;
    Ok(response_text(&mut response))
}

fn response_text(response: &mut surrealdb::Response) -> String {
    let mut text = String::new();
    for index in 0usize..16 {
        let Ok(value) = response.take::<surrealdb::Value>(index) else {
            continue;
        };
        let piece = value.to_string();
        if piece == "NONE" || piece.is_empty() {
            continue;
        }
        text.push_str(&piece);
        text.push('\n');
    }
    text
}

fn record_ids(text: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    for (at, _) in text.match_indices("_repl_log:") {
        let rest = &text[at + "_repl_log:".len()..];
        let num: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        if let Ok(n) = num.parse() {
            ids.push(n);
        }
    }
    ids
}

/// `fence` must not match the suffix of `applied_fence`.
fn field_i64_word(text: &str, field: &str) -> Option<i64> {
    let mut rest = text;
    while let Some(at) = rest.find(field) {
        let boundary = at == 0
            || !matches!(rest.as_bytes()[at - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_');
        rest = &rest[at + field.len()..];
        if !boundary {
            continue;
        }
        let num: String = rest
            .chars()
            .skip_while(|c| !c.is_ascii_digit() && *c != '-')
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        return num.parse().ok();
    }
    None
}

fn field_i64(text: &str, field: &str) -> Option<i64> {
    let rest = text.split(field).nth(1)?;
    let num: String = rest
        .chars()
        .skip_while(|c| !c.is_ascii_digit() && *c != '-')
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    num.parse().ok()
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_transient_engine_error_is_resent_not_refused() {
        for msg in [
            "Failed to commit transaction due to a read or write conflict. This transaction can be retried",
            "The query was not executed due to a cancelled transaction",
            "The query was not executed because it exceeded the timeout",
            "The datastore is shutting down",
        ] {
            assert!(
                matches!(SendError::from_query(msg), SendError::Resource(_)),
                "{msg}"
            );
        }
        for msg in [
            "Found 500 for field `n`, with record `row:0`, but field must conform to: $value < 100",
            "Couldn't coerce value for field `n`",
        ] {
            assert!(
                matches!(SendError::from_query(msg), SendError::Body(_)),
                "{msg}"
            );
        }
    }

    use super::{fences_from_rows, sql_summary, surreal_display_json, SendError};

    /// scale-audit L12: a result set that converts is neither formatted nor
    /// cloned on its way to JSON; a row `from_value` refuses is formatted
    /// once, for the `Display` fallback. Counted on this thread.
    #[cfg(feature = "fault")]
    #[test]
    fn a_result_set_is_not_copied_on_its_way_to_json() {
        use super::{result_copies, result_to_json};
        let rows: surrealdb::Value = "[{ id: 'row:1', n: 1 }, { id: 'row:2', n: 2 }]"
            .parse()
            .unwrap();
        let before = result_copies();
        let json = result_to_json(rows, true).unwrap();
        assert_eq!(
            json,
            serde_json::json!([{ "id": "row:1", "n": 1 }, { "id": "row:2", "n": 2 }])
        );
        assert_eq!(
            result_copies() - before,
            0,
            "a result set that converts is copied on its way to JSON"
        );

        let rows: surrealdb::Value = "[{ id: row:1, n: 1 }]".parse().unwrap();
        let before = result_copies();
        let json = result_to_json(rows, true).unwrap();
        assert_eq!(json, serde_json::json!([{ "id": "row:1", "n": 1 }]));
        assert_eq!(
            result_copies() - before,
            1,
            "a row that does not convert is formatted once, for the fallback"
        );

        let rows: surrealdb::Value = "[{ id: row:1, n: 1 }]".parse().unwrap();
        let before = result_copies();
        let err = result_to_json(rows, false).expect_err("no fallback");
        assert!(err.to_string().contains("do not convert"));
        assert_eq!(
            result_copies() - before,
            0,
            "no fallback: nothing is formatted"
        );
    }

    /// scale-audit L12: every kind `converts_to_json` lists converts, and
    /// the kinds SurrealDB answers a `SELECT` with that it does not list are
    /// refused by `from_value` (surrealdb 2.7.0), so the list never says
    /// "converts" of a reply that does not.
    #[test]
    fn the_kinds_from_value_refuses_are_not_listed() {
        use super::converts_to_json;
        use surrealdb::sql::{Bytes, Constant, Table, Value as Core};
        let listed = [
            "NONE",
            "NULL",
            "true",
            "1",
            "1.5f",
            "1.5dec",
            "-3",
            "'str'",
            "1s",
            "d'2026-01-01T00:00:00Z'",
            "[1, 'a', NONE]",
            "{ a: 1, b: NONE }",
            "{ a: [1, { b: d'2026-01-01T00:00:00Z', c: 2s }] }",
        ];
        for text in listed {
            let value: surrealdb::Value = text.parse().unwrap();
            assert!(converts_to_json(value.into_inner_ref()), "{text}");
            assert!(
                surrealdb::value::from_value::<serde_json::Value>(value.clone()).is_ok(),
                "{text}"
            );
        }
        let refused = [
            "u'123e4567-e89b-12d3-a456-426614174000'",
            "row:1",
            "{ id: row:1, n: 1 }",
            "{ id: u'123e4567-e89b-12d3-a456-426614174000' }",
            "{ type: 'Point', coordinates: [1.0, 2.0] }",
            "$p",
            "a.b",
            "/ab*c/",
            "<int> 1",
            "{ 1 + 1 }",
            "1..5",
            "fn::x()",
            "1 + 2",
            "<future> { 1 }",
            "| $x | { $x }",
            "(1)",
        ];
        for text in refused {
            let value: surrealdb::Value = text.parse().unwrap();
            assert!(!converts_to_json(value.into_inner_ref()), "{text}");
            assert!(
                surrealdb::value::from_value::<serde_json::Value>(value).is_err(),
                "{text}"
            );
        }
        let built: Vec<(&str, Core)> = vec![
            ("Bytes", Core::Bytes(Bytes::from(vec![1_u8, 2, 3]))),
            ("Constant", Core::Constant(Constant::MathE)),
            (
                "Mock",
                Core::Mock(surrealdb::sql::Mock::Count("x".into(), 1)),
            ),
        ];
        for (name, core) in built {
            assert!(!converts_to_json(&core), "{name}");
            assert!(
                surrealdb::value::from_value::<serde_json::Value>(surrealdb::Value::from_inner(
                    core
                ))
                .is_err(),
                "{name}"
            );
        }
        // The one kind found that converts without being listed: it is
        // formatted first and then converted.
        let table = surrealdb::Value::from_inner(Core::Table(Table::from("tbl")));
        assert!(!converts_to_json(table.into_inner_ref()));
        assert!(surrealdb::value::from_value::<serde_json::Value>(table).is_ok());
    }

    #[test]
    fn sql_summary_keeps_only_keyword_and_byte_length() {
        let sql = "  SELECT * FROM secret_table WHERE token = 's3cr3t_value';";
        let summary = sql_summary(sql);
        assert_eq!(summary, format!("SELECT ({} bytes)", sql.len()));
        assert!(!summary.contains("secret_table"));
        assert!(!summary.contains("s3cr3t_value"));

        assert_eq!(sql_summary(""), "<empty> (0 bytes)");
        assert_eq!(sql_summary("   "), "<empty> (3 bytes)");
        assert_eq!(sql_summary("DELETE doc:1;"), "DELETE (13 bytes)");
    }

    /// A record id does not convert to JSON (`from_value` fails on it): a row
    /// that carries one is read with its id as a string. Text is all the
    /// `Display` fallback could offer.
    #[test]
    fn a_record_id_row_is_not_json() {
        let row: surrealdb::Value =
            "{ id: _repl_log:5, fence: 1, tag: 't', body: { statements: [], params: {} } }"
                .parse()
                .unwrap();
        assert!(surrealdb::value::from_value::<serde_json::Value>(row.clone()).is_err());
        let cast: surrealdb::Value =
            "{ id: '_repl_log:5', fence: 1, tag: 't', body: { statements: [], params: {} } }"
                .parse()
                .unwrap();
        let json = surrealdb::value::from_value::<serde_json::Value>(cast.clone()).unwrap();
        assert_eq!(json["id"], "_repl_log:5");
        assert_eq!(json["body"]["statements"], serde_json::json!([]));
    }

    #[test]
    fn record_ids_become_json_strings() {
        let parsed = surreal_display_json("[{ id: row:1, n: 1 }]").unwrap();
        assert_eq!(parsed, serde_json::json!([{"id": "row:1", "n": 1}]));
    }

    #[test]
    fn a_log_range_keeps_each_fence() {
        let rows = serde_json::json!([
            {"id": "_repl_log:1", "fence": 1},
            {"id": "_repl_log:2", "fence": 9},
            {"id": {"tb": "_repl_log", "id": 3}, "fence": 1}
        ]);
        assert_eq!(
            fences_from_rows(&rows),
            std::collections::BTreeMap::from([(1, 1), (2, 9), (3, 1)])
        );
        assert!(fences_from_rows(&serde_json::json!([])).is_empty());
    }

    #[test]
    fn a_logged_body_round_trips() {
        let text = r#"{ statements: ["UPSERT row:1 SET n = $p0;"], params: { p0: "a" }, at: d'2026-10-08T00:00:00Z' }"#;
        let parsed = surreal_display_json(text).unwrap();
        assert_eq!(parsed["statements"][0], "UPSERT row:1 SET n = $p0;");
        assert_eq!(parsed["params"]["p0"], "a");
        assert_eq!(parsed["at"], "2026-10-08T00:00:00Z");
    }

    /// scale-audit M13: the reply text is the guard's own object, whose key
    /// is `status` as the script writes it; the status word is read without
    /// lowercasing the text.
    #[test]
    fn the_status_word_is_read_from_the_guard_reply() {
        use super::{reply_from_text, status_word, ApplyStatus};
        let ok = "{ applied_fence: 7, applied_lsn: 4, status: 'ok' }";
        let reply = reply_from_text(ok).expect("an ok reply");
        assert!(matches!(reply.status, ApplyStatus::Ok));
        assert_eq!((reply.applied_lsn, reply.applied_fence), (4, 7));
        let already = "{ status: 'already', applied_lsn: 4, applied_fence: 7 }";
        let reply = reply_from_text(already).expect("an already reply");
        assert!(matches!(reply.status, ApplyStatus::Already));
        assert_eq!((reply.applied_lsn, reply.applied_fence), (4, 7));
        assert_eq!(status_word("{ status: 'already' }"), Some("already"));
        assert_eq!(status_word("{ status: \"OK\" }"), Some("ok"));
        assert_eq!(
            status_word("{ Status: 'ok' }"),
            None,
            "the key is found as the script writes it"
        );
        assert_eq!(status_word("{ applied_lsn: 1 }"), None);
        assert_eq!(status_word(""), None);
    }

    #[test]
    fn closed_at_assertion_is_body_not_transport() {
        let err = surrealdb::Error::Api(surrealdb::error::Api::Query(
            "Found NONE for field closed_at, but expected a datetime".into(),
        ));
        assert!(matches!(SendError::from(err), SendError::Body(_)));
    }

    #[test]
    fn websocket_error_is_transport() {
        let err = surrealdb::Error::Api(surrealdb::error::Api::Ws("connection closed".into()));
        assert!(matches!(SendError::from(err), SendError::Transport(_)));
    }

    #[test]
    fn query_disk_full_is_resource() {
        let err = surrealdb::Error::Api(surrealdb::error::Api::Query(
            "no space left on device".into(),
        ));
        assert!(matches!(SendError::from(err), SendError::Resource(_)));
    }

    #[test]
    fn engine_and_io_errors_are_resource_not_body() {
        let io_err = surrealdb::Error::Db(surrealdb::error::Db::Io(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        )));
        assert!(
            matches!(SendError::from(io_err), SendError::Resource(_)),
            "Db::Io(ConnectionReset) must be Resource"
        );
        for msg in [
            "I/O error: connection reset",
            "Query execution beyond memory threshold",
            "The database is in read-and-deletion-only mode",
            "There was a problem with the datastore transaction",
            "no space left on device",
        ] {
            assert!(
                matches!(SendError::from_query(msg), SendError::Resource(_)),
                "expected Resource for: {msg}"
            );
        }
        let thrown = surrealdb::Error::Db(surrealdb::error::Db::Thrown("timed out".into()));
        assert!(
            matches!(SendError::from(thrown), SendError::Body(_)),
            "Db::Thrown with 'timed out' must stay Body"
        );
    }

    #[test]
    fn guard_reply_classified_only_before_first_body_statement() {
        use super::classify_statement_error;
        use crate::guard::{ApplyStatus, FIRST_BODY_STATEMENT};
        assert_eq!(
            classify_statement_error(FIRST_BODY_STATEMENT - 1, "__repl_fenced__"),
            Some(ApplyStatus::Fenced)
        );
        assert_eq!(
            classify_statement_error(FIRST_BODY_STATEMENT, "__repl_fenced__"),
            None
        );
        assert_eq!(
            classify_statement_error(FIRST_BODY_STATEMENT, "fenced"),
            None
        );
        assert_eq!(
            classify_statement_error(FIRST_BODY_STATEMENT + 1, "__repl_divergent__"),
            None
        );
    }

    #[test]
    fn missing_ns_or_db_is_not_a_failed_read() {
        assert!(super::missing_ns_or_db(&anyhow::anyhow!(
            "The database 'x' does not exist"
        )));
        assert!(super::missing_ns_or_db(&anyhow::anyhow!(
            "The namespace 'search' does not exist"
        )));
        assert!(
            !super::missing_ns_or_db(&anyhow::anyhow!(
                "An error occurred: Throw on `THROW \"state-fail\"`"
            )),
            "a throw is a failed read, not a missing database"
        );
    }

    #[tokio::test]
    async fn dial_refuses_https_downgrade() {
        let cfg = crate::config::Config::from_env();
        let err = super::dial_as("https://127.0.0.1:1", &cfg, super::Signin::Root)
            .await
            .expect_err("https:// must be refused");
        let msg = format!("{err:#}").to_ascii_lowercase();
        assert!(
            msg.contains("downgrade"),
            "error should name the downgrade, got: {msg}"
        );
    }

    /// scale-audit L1: a node off loopback on a plaintext url is refused
    /// before the dial, whatever the credentials. The port is not a number so
    /// the SDK would refuse to parse it: the refusal must come from the
    /// policy, not from the dial. It is a transport error, so a copy counts as
    /// not reached and the router ejects the node; it is not a sign-in refusal.
    #[tokio::test]
    async fn dial_refuses_a_non_loopback_plaintext_node() {
        let cfg = crate::config::Config::from_lookup(|_| None);
        let err = super::dial_as("ws://10.0.0.5:x", &cfg, super::Signin::Root)
            .await
            .expect_err("a non-loopback plaintext node must be refused");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("off loopback") && msg.contains("wss://"),
            "error should refuse the node by policy, got: {msg}"
        );
        assert!(
            err.downcast_ref::<SendError>()
                .is_some_and(SendError::is_transport),
            "the refusal must be a transport error, got: {msg}"
        );
        assert!(
            !super::signin_refused(&err),
            "the refusal is not a sign-in the node answered: {msg}"
        );
        // TLS alone does not excuse the default password: refused before the
        // dial, before `REPL_TLS_CA` is even read.
        let err = super::dial_as("wss://10.0.0.5:8000", &cfg, super::Signin::Root)
            .await
            .expect_err("the default password off loopback must be refused");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("SURREAL_PASS")
                && !msg.contains("plaintext")
                && !msg.contains("REPL_TLS_CA"),
            "error should name the default password, got: {msg}"
        );
    }

    #[test]
    fn tls_config_refuses_empty_ca_path() {
        let err = super::tls_config("").expect_err("empty REPL_TLS_CA must be refused");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("REPL_TLS_CA"),
            "error should name REPL_TLS_CA, got: {msg}"
        );
    }

    #[test]
    fn log_sizes_are_in_lsn_order_and_a_bodyless_row_counts_zero() {
        let rows = serde_json::json!([
            {"id": "_repl_log:3", "bytes": 12},
            {"id": "_repl_log:1", "bytes": 3_900_000},
            {"id": "_repl_log:2"}
        ]);
        assert_eq!(
            super::sizes_from_rows(&rows),
            vec![(1, 3_900_000), (2, 0), (3, 12)]
        );
        assert_eq!(
            super::sizes_from_rows(&serde_json::json!({"id": "_repl_log:5", "bytes": 7})),
            vec![(5, 7)]
        );
        assert!(super::sizes_from_rows(&serde_json::json!([])).is_empty());
        assert!(super::sizes_from_rows(&serde_json::Value::Null).is_empty());
    }

    #[test]
    fn message_cap_covers_a_catch_up_window_and_one_entry() {
        let cfg = crate::config::Config::from_lookup(|_| None);
        let largest_reply = cfg.catchup_bytes.saturating_add(u64::from(cfg.entry_bytes));
        let cap = u64::try_from(super::MAX_MESSAGE_BYTES).unwrap();
        assert!(cap > largest_reply, "cap {cap} must exceed {largest_reply}");
        super::socket_config().expect("the SDK accepts its own buffer defaults");
    }

    /// scale-audit M18: a SurrealQL string escapes a backslash and a quote
    /// with a backslash; a doubled quote is a parse error in 2.x.
    #[test]
    fn a_password_literal_escapes_backslash_and_quote() {
        assert_eq!(super::string_literal("plain"), "'plain'");
        assert_eq!(super::string_literal(""), "''");
        assert_eq!(super::string_literal("p'ass\\w"), "'p\\'ass\\\\w'");
    }

    /// scale-audit M18: the reader's name is a quoted identifier (M2's rule)
    /// and its password an escaped literal, so neither can end the statement.
    #[test]
    fn the_reader_definition_quotes_the_name_and_escapes_the_password() {
        let sql = super::reader_definition("venus_reader", "p'ass\\w").unwrap();
        assert_eq!(
            sql,
            "DEFINE USER IF NOT EXISTS venus_reader ON NAMESPACE PASSWORD 'p\\'ass\\\\w' ROLES VIEWER;"
        );
        let sql = super::reader_definition("re'ader", "x").unwrap();
        assert_eq!(
            sql,
            "DEFINE USER IF NOT EXISTS ⟨re'ader⟩ ON NAMESPACE PASSWORD 'x' ROLES VIEWER;"
        );
        let sql = super::reader_definition("x'; REMOVE DATABASE v; --", "x").unwrap();
        assert_eq!(
            sql,
            "DEFINE USER IF NOT EXISTS ⟨x'; REMOVE DATABASE v; --⟩ ON NAMESPACE PASSWORD 'x' ROLES VIEWER;"
        );
        assert!(super::reader_definition("x⟩ y", "x").is_err());
        assert!(super::reader_definition("", "x").is_err());
    }

    #[test]
    fn a_refused_signin_is_not_a_transport_error() {
        let err = anyhow::Error::new(super::SigninRefused {
            text: "There was a problem with authentication".to_string(),
        })
        .context("dial");
        assert!(super::signin_refused(&err));
        assert_eq!(
            format!("{err:#}"),
            "dial: signin refused: There was a problem with authentication"
        );
        assert!(!super::signin_refused(&anyhow::anyhow!(
            "ws 127.0.0.1:1: refused"
        )));
    }

    /// scale-audit L8: a dial that did not answer is kept for one probe
    /// interval and only for the url it was to; past the interval, and for a
    /// node whose url changed, the dial goes out.
    #[test]
    fn an_unanswered_dial_is_kept_for_one_probe_interval_for_its_url() {
        use super::{withheld, Negative};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let life = Duration::from_secs(1);
        assert!(!withheld(None, "ws://127.0.0.1:1", now));
        let kept = Negative {
            url: "ws://127.0.0.1:1".to_string(),
            until: now + life,
        };
        assert!(withheld(Some(&kept), "ws://127.0.0.1:1", now));
        assert!(
            !withheld(Some(&kept), "ws://127.0.0.1:1", now + life),
            "kept for one interval, not longer"
        );
        assert!(
            !withheld(Some(&kept), "ws://127.0.0.1:2", now),
            "a node whose url changed is dialed"
        );
    }

    /// scale-audit L8: the single-flight key is the socket class and the
    /// node, so the live socket, the probe and each pool of one node dial
    /// each on its own, and every caller of one class shares one dial.
    #[test]
    fn the_dial_lock_is_per_class_and_node() {
        let key = super::dial_key;
        assert_eq!(key(super::LIVE, "3"), key(super::LIVE, "3"));
        assert_eq!(key(super::PROBE, "3"), key(super::PROBE, "3"));
        assert_ne!(key(super::LIVE, "3"), key(super::PROBE, "3"));
        assert_ne!(key(super::LIVE, "3"), key("maint", "3"));
        assert_ne!(key("read", "3\u{1f}search"), key("read", "3\u{1f}graph"));
        assert_ne!(key("read", "3\u{1f}search"), key(super::LIVE, "3"));
    }

    /// scale-audit L8: a dial that timed out reads as `Unanswered` through
    /// the `SendError` that carries it; a dial the node refused and a sign-in
    /// the node refused do not. The error handed back for a kept dial is a
    /// transport error that still tells a pause from a stopped host.
    #[test]
    fn a_kept_dial_failure_still_tells_a_pause_from_a_stopped_host() {
        use super::{kept_error, transport, unanswered, SendError, Unanswered, DIAL_TIMEOUT};
        let paused = anyhow::Error::from(SendError::Transport(
            anyhow::Error::new(Unanswered).context("dial ws://127.0.0.1:1"),
        ));
        assert!(unanswered(&paused) && transport(&paused));
        let wrapped = paused.context("read_one");
        assert!(unanswered(&wrapped), "{wrapped:#}");
        let stopped = anyhow::Error::from(SendError::Transport(anyhow::anyhow!(
            "ws 127.0.0.1:1: Connection refused"
        )));
        assert!(!unanswered(&stopped) && transport(&stopped));
        let refused_signin = anyhow::Error::new(super::SigninRefused {
            text: "There was a problem with authentication".to_string(),
        });
        assert!(!unanswered(&refused_signin) && !transport(&refused_signin));

        let handed_back = kept_error("3");
        assert!(
            unanswered(&handed_back) && transport(&handed_back),
            "{handed_back:#}"
        );
        assert!(
            format!("{handed_back:#}").contains(&format!("{DIAL_TIMEOUT:?}")),
            "{handed_back:#}"
        );
    }

    /// scale-audit L8: `DialGate` keeps a node's unanswered dial for the
    /// interval it is given (at most the dial bound), forgets it on a dial
    /// that goes through, and keeps nothing for a refusal or a sign-in the
    /// node answered.
    #[test]
    fn the_gate_keeps_a_failure_until_it_is_forgotten() {
        use super::{DialGate, SendError, Unanswered, KEPT_MAX};
        use std::time::{Duration, Instant};
        let gate = DialGate::default();
        let now = Instant::now();
        let url = "ws://127.0.0.1:1";
        assert!(!gate.withheld("3", url, now));
        let paused = anyhow::Error::from(SendError::Transport(
            anyhow::Error::new(Unanswered).context("dial"),
        ));
        gate.settled("3", url, Some(&paused), now, Duration::from_secs(1));
        assert!(gate.withheld("3", url, now + Duration::from_millis(500)));
        assert!(
            !gate.withheld("3", "ws://127.0.0.1:2", now),
            "another url of the node is dialed"
        );
        assert!(!gate.withheld("4", url, now), "per node");
        gate.settled("3", url, None, now, Duration::from_secs(1));
        assert!(!gate.withheld("3", url, now), "a dial through");
        // A long probe interval keeps the node undialed for at most
        // `KEPT_MAX`: it may have come back.
        gate.settled("3", url, Some(&paused), now, Duration::from_secs(60));
        assert!(gate.withheld("3", url, now + KEPT_MAX - Duration::from_millis(1)));
        assert!(!gate.withheld("3", url, now + KEPT_MAX));
        let stopped = anyhow::Error::from(SendError::Transport(anyhow::anyhow!(
            "ws 127.0.0.1:1: Connection refused"
        )));
        gate.settled("3", url, Some(&stopped), now, Duration::from_secs(1));
        assert!(!gate.withheld("3", url, now), "a refusal is not kept");
        let refused_signin = anyhow::Error::new(super::SigninRefused {
            text: "no".to_string(),
        });
        gate.settled("3", url, Some(&paused), now, Duration::from_secs(1));
        gate.settled("3", url, Some(&refused_signin), now, Duration::from_secs(1));
        assert!(
            !gate.withheld("3", url, now),
            "a node that answered is not kept"
        );
    }

    /// scale-audit L8: a dial to an address that accepts the connection and
    /// never completes the handshake ends at `DIAL_TIMEOUT` as `Unanswered`,
    /// a transport error; a dial to a closed port is refused at once and is
    /// not `Unanswered`. The two are told apart on loopback.
    #[tokio::test]
    async fn a_dial_to_a_black_hole_ends_at_the_bound_unanswered() {
        use super::{transport, unanswered, DIAL_TIMEOUT};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("blackhole bind");
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let held = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut held = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => held.push(stream),
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        let cfg = crate::config::Config::from_lookup(|_| None);
        let started = Instant::now();
        let err = super::dial_as(&url, &cfg, super::Signin::Root)
            .await
            .expect_err("a black hole is not dialed through");
        let elapsed = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        held.join().unwrap();
        assert!(unanswered(&err) && transport(&err), "{err:#}");
        assert!(
            elapsed >= DIAL_TIMEOUT && elapsed < DIAL_TIMEOUT + Duration::from_secs(2),
            "{elapsed:?}"
        );
        // A closed port resets the connection: refused at once, not a pause.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let started = Instant::now();
        let err = super::dial_as(&url, &cfg, super::Signin::Root)
            .await
            .expect_err("a closed port refuses");
        assert!(transport(&err), "{err:#}");
        assert!(!unanswered(&err), "a refusal is not a pause: {err:#}");
        assert!(started.elapsed() < DIAL_TIMEOUT, "{:?}", started.elapsed());
    }
}

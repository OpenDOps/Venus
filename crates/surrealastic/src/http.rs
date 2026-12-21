//! `GET /export` and `POST /import` on one SurrealDB node. The SDK's WebSocket
//! engine has neither, and the client stays on `protocol-ws`, so this is a
//! minimal HTTP client: one request per connection, asked as HTTP/1.1 so that
//! a body of no known length comes chunked and must reach its terminator — a
//! connection that ends earlier is a truncated transfer, an error, never a
//! shorter body (scale-audit M16). Export streams the response body into a
//! file only this process can read, in a directory only it can enter. Import
//! sends that file with `Content-Length`, from the handle the export wrote
//! through, and the file goes with the dump. `https://` and `wss://` nodes use
//! `rustls` with the configured CA. Every request has a connect timeout, a
//! per-read timeout and an overall deadline.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::config::Config;

/// One read or write on the socket: a peer silent this long is an error.
const IO_TIMEOUT: Duration = Duration::from_secs(120);
/// The connect itself (scale-audit M16): `TcpStream::connect` has no bound,
/// so a black-holed host held the copy lock and a build slot for as long as
/// the system's own SYN retry.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HEAD_MAX: usize = 64 * 1024;
const RESPONSE_MAX: u64 = 8 * 1024 * 1024;
/// The longest chunk-size or trailer line accepted.
const LINE_MAX: usize = 16 * 1024;

/// On-disk SurrealQL dump (scale-audit M16): one file made with `O_EXCL` and
/// mode 0600 inside a new directory only this process can enter (mode 0700,
/// a random name), both gone when the dump is. The handle stays open from
/// the export to the import, which reads the dump through it: nothing can be
/// put in the file's place between the two, and no name is there to guess.
#[derive(Debug)]
pub(crate) struct Dump {
    /// The private directory, made by `tempfile` and removed by `Drop`.
    dir: PathBuf,
    file: File,
}

impl Dump {
    /// An empty dump in a new private directory under `spool`, or under the
    /// process's temp directory when `None`.
    fn create(spool: Option<&Path>) -> anyhow::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("surrealastic-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let base = spool.map_or_else(std::env::temp_dir, Path::to_path_buf);
        let dir = builder
            .tempdir_in(base)
            .context("create dump directory")?
            .keep();
        let path = dir.join("dump.surql");
        let file =
            new_private_file(&path).with_context(|| format!("create dump {}", path.display()))?;
        Ok(Self { dir, file })
    }

    /// The dump file's path, inside its private directory.
    #[cfg(test)]
    fn path(&self) -> PathBuf {
        self.dir.join("dump.surql")
    }

    pub(crate) fn len(&self) -> u64 {
        self.file.metadata().map(|meta| meta.len()).unwrap_or(0)
    }
}

impl Drop for Dump {
    /// The file handle closes with the dump; its directory goes here.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `O_EXCL`: a file already at the name is refused, not followed or
/// overwritten. Mode 0600, whatever the umask.
#[cfg(unix)]
fn new_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn new_private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

/// `GET /version`. Both dev nodes run one image, so a test substitutes a
/// string when it needs them to differ (divergence.md step 5).
pub(crate) async fn version(config: &Config, url: &str) -> anyhow::Result<String> {
    let request = Request::new(config, url, "GET", "/version", "search", "main", None)?;
    let where_ = url.to_string();
    let (status, body) = tokio::task::spawn_blocking(move || request.send())
        .await
        .context("version task")??;
    if status != 200 {
        anyhow::bail!("version {where_}: HTTP {status}");
    }
    Ok(String::from_utf8_lossy(&body).trim().to_string())
}

/// The whole database as SurrealQL: definitions, then rows. Streamed to a
/// private file; the dump is not held in memory.
pub(crate) async fn export(
    config: &Config,
    url: &str,
    namespace: &str,
    database: &str,
) -> anyhow::Result<Dump> {
    let request = export_request(config, url, namespace, database, None)?;
    tokio::task::spawn_blocking(move || request.recv_dump())
        .await
        .context("export task")?
}

/// Test hook (scale-audit M16): an export whose source dies after `after`
/// bytes of the body.
#[cfg(feature = "fault")]
pub(crate) async fn export_truncated(
    config: &Config,
    url: &str,
    namespace: &str,
    database: &str,
    after: u64,
) -> anyhow::Result<Dump> {
    let request = export_request(config, url, namespace, database, Some(after))?;
    tokio::task::spawn_blocking(move || request.recv_dump())
        .await
        .context("export task")?
}

/// The `GET /export` request; under `fault`, one whose body ends after
/// `truncate_after` bytes.
#[cfg_attr(not(feature = "fault"), allow(unused_variables))]
fn export_request(
    config: &Config,
    url: &str,
    namespace: &str,
    database: &str,
    truncate_after: Option<u64>,
) -> anyhow::Result<Request> {
    let mut request = Request::new(config, url, "GET", "/export", namespace, database, None)?;
    #[cfg(feature = "fault")]
    {
        request.truncate_after = truncate_after;
    }
    Ok(request)
}

/// Run an export's SurrealQL against `database`. Any statement error fails
/// it. The dump — its file and its directory — is deleted when this returns.
pub(crate) async fn import(
    config: &Config,
    url: &str,
    namespace: &str,
    database: &str,
    mut dump: Dump,
) -> anyhow::Result<()> {
    validate_dump_file(&mut dump.file)?;
    dump.file.seek(SeekFrom::Start(0))?;
    let token = signin_namespace(
        config,
        url,
        namespace,
        &config.import_user,
        config.import_password(),
    )
    .await?;
    let len = dump.len();
    let request = Request::new_with_auth_header(
        config,
        &format!("Bearer {token}"),
        url,
        "POST",
        "/import",
        namespace,
        database,
        Some(len),
    )?;
    let (status, outcome) = tokio::task::spawn_blocking(move || {
        let result = request.send_import(&mut dump.file);
        drop(dump);
        result
    })
    .await
    .context("import task")??;
    if status != 200 || outcome.failed {
        match outcome.failed_index {
            Some(index) => anyhow::bail!(
                "import {url}: HTTP {status}: statement {index} failed ({} bytes)",
                outcome.bytes
            ),
            None => anyhow::bail!(
                "import {url}: HTTP {status}: import failed ({} bytes)",
                outcome.bytes
            ),
        }
    }
    Ok(())
}

/// Sign in as a namespace-scoped user via `POST /signin` and return the JWT
/// bearer token. On SurrealDB 2.7.0, `Authorization: Basic` on `/import`
/// authenticates root users; a namespace user authenticates via `/signin` and
/// `Authorization: Bearer <token>` (review H5).
async fn signin_namespace(
    config: &Config,
    url: &str,
    namespace: &str,
    user: &str,
    pass: &str,
) -> anyhow::Result<String> {
    let payload = serde_json::json!({
        "ns": namespace,
        "user": user,
        "pass": pass,
    })
    .to_string();
    let request = Request::new_json(config, url, "POST", "/signin", payload)?;
    let where_ = url.to_string();
    let (status, body) = tokio::task::spawn_blocking(move || request.send())
        .await
        .context("signin task")??;
    let text = lossy(&body);
    if status != 200 {
        anyhow::bail!("signin {where_}: HTTP {status}: {}", clip(&text));
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("signin {where_} response"))?;
    parsed
        .get("token")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .with_context(|| format!("signin {where_} missing token"))
}

/// Reject dump lines that start with `USE`, `DEFINE USER`, or `REMOVE` before
/// posting peer data to `/import` (review H5). Read from the export's own
/// handle; the caller rewinds it before the send.
fn validate_dump_file(dump: &mut File) -> anyhow::Result<()> {
    for (index, line) in BufReader::new(dump).lines().enumerate() {
        let line = line.with_context(|| format!("read dump line {}", index + 1))?;
        validate_dump_line(&line).with_context(|| format!("dump line {} refused", index + 1))?;
    }
    Ok(())
}

fn validate_dump_line(line: &str) -> anyhow::Result<()> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with("--") {
        return Ok(());
    }
    let mut tokens = trimmed.split_whitespace();
    let Some(first) = tokens.next() else {
        return Ok(());
    };
    if first.eq_ignore_ascii_case("use") {
        anyhow::bail!("dump refuses USE");
    }
    if first.eq_ignore_ascii_case("remove") {
        anyhow::bail!("dump refuses REMOVE");
    }
    if first.eq_ignore_ascii_case("define")
        && tokens
            .next()
            .is_some_and(|second| second.eq_ignore_ascii_case("user"))
    {
        anyhow::bail!("dump refuses DEFINE USER");
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct ImportItem {
    status: Option<String>,
    result: Option<serde_json::Value>,
}

struct ImportOutcome {
    failed: bool,
    bytes: u64,
    failed_index: Option<usize>,
}

struct CountingReader<R> {
    inner: R,
    bytes: u64,
}

impl<R> CountingReader<R> {
    fn new(inner: R) -> Self {
        Self { inner, bytes: 0 }
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes = self.bytes.saturating_add(n as u64);
        Ok(n)
    }
}

fn skip_ws(reader: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(());
        }
        let non_ws = buf.iter().position(|b| !b.is_ascii_whitespace());
        match non_ws {
            Some(0) => return Ok(()),
            Some(n) => {
                reader.consume(n);
                return Ok(());
            }
            None => {
                let len = buf.len();
                reader.consume(len);
            }
        }
    }
}

fn peek_byte(reader: &mut impl BufRead) -> std::io::Result<Option<u8>> {
    let buf = reader.fill_buf()?;
    Ok(buf.first().copied())
}

/// Stream an import response incrementally, checking each status object without
/// buffering the whole response in memory. One error is SurrealDB's own: an
/// export declares a field `f` of an array type, which also declares `f[*]`,
/// and then declares `f[*]` again, so importing that export into an empty
/// database fails on "The field 'f[*]' already exists". That one is not a
/// failure. Any other error is. An answer that is not the usual JSON list fails
/// on any `ERR`, and so does an empty one: the node answers a list even to an
/// empty import. A list the connection ends before closing is a truncated
/// answer (scale-audit E10), not a list of the successes that arrived.
fn read_import_response(reader: &mut (impl Read + ?Sized)) -> anyhow::Result<ImportOutcome> {
    let mut buf = BufReader::new(CountingReader::new(reader));
    skip_ws(&mut buf).context("read import response")?;
    let mut failed_index = None;
    let failed = if peek_byte(&mut buf).context("read import response")? == Some(b'[') {
        buf.consume(1);
        let mut failed = false;
        let mut index = 0usize;
        loop {
            skip_ws(&mut buf).context("read import response")?;
            match peek_byte(&mut buf).context("read import response")? {
                Some(b']') => break,
                None => {
                    failed = true;
                    failed_index = Some(index);
                    break;
                }
                Some(b',') => {
                    buf.consume(1);
                    skip_ws(&mut buf).context("read import response")?;
                }
                _ => {}
            }
            let mut de = serde_json::Deserializer::from_reader(&mut buf);
            match <ImportItem as serde::Deserialize>::deserialize(&mut de) {
                Ok(item) => {
                    if item.status.as_deref() == Some("ERR") {
                        let message = item.result.as_ref().and_then(|r| r.as_str()).unwrap_or("");
                        if !implied_element_field(message) {
                            failed = true;
                            failed_index = Some(index);
                            break;
                        }
                    }
                    index += 1;
                }
                Err(_) => {
                    failed = true;
                    failed_index = Some(index);
                    break;
                }
            }
        }
        failed
    } else {
        const NEEDLE: &[u8] = b"\"status\":\"ERR\"";
        let mut window = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut total = 0u64;
        let mut failed = false;
        loop {
            let n = buf.read(&mut chunk).context("read import response")?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > RESPONSE_MAX {
                anyhow::bail!("response body exceeds limit ({RESPONSE_MAX} bytes)");
            }
            window.extend_from_slice(&chunk[..n]);
            if window.windows(NEEDLE.len()).any(|w| w == NEEDLE) {
                failed = true;
                break;
            }
            if window.len() >= NEEDLE.len() {
                let keep = NEEDLE.len() - 1;
                let drain = window.len() - keep;
                window.drain(..drain);
            }
        }
        // Nothing at all came back (E10): the node's answer was cut before
        // its first byte.
        failed || total == 0
    };
    let bytes = buf.into_inner().bytes;
    Ok(ImportOutcome {
        failed,
        bytes,
        failed_index,
    })
}

#[cfg(test)]
fn import_failed(text: &str) -> bool {
    read_import_response(&mut text.as_bytes())
        .map(|outcome| outcome.failed)
        .unwrap_or(true)
}

/// "The field '<name>' already exists" for a field SurrealDB defines by itself,
/// which the export still writes out: the element field `<name>[*]` of an array
/// field (review H10), and `in` and `out` of a `TYPE RELATION` table (graph
/// edges, step 13). Any other existing field is a real conflict.
fn implied_element_field(message: &str) -> bool {
    message
        .strip_prefix("The field '")
        .and_then(|rest| rest.strip_suffix("' already exists"))
        .is_some_and(|name| name.ends_with("[*]") || name == "in" || name == "out")
}

fn parse_endpoint(
    config: &Config,
    url: &str,
) -> anyhow::Result<(String, u16, String, Option<Arc<rustls::ClientConfig>>)> {
    // The request carries the root pair as Basic auth: a node off loopback on
    // a plaintext url, or on the default password, gets no request (scale-audit
    // L1).
    config.check_node_url(url)?;
    let (secure, rest) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("wss://"))
    {
        (true, rest)
    } else {
        let rest = url
            .strip_prefix("http://")
            .or_else(|| url.strip_prefix("ws://"))
            .unwrap_or(url);
        (false, rest)
    };
    let authority = rest.trim_end_matches('/');
    // The authority is the request's `Host` header (review M2).
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        anyhow::bail!("invalid node url {url:?}: the authority must not be empty or contain whitespace or control characters");
    }
    let (host, port) = if authority.starts_with('[') {
        let addr: std::net::SocketAddr = authority
            .parse()
            .with_context(|| format!("invalid IPv6 authority in {url}"))?;
        (addr.ip().to_string(), addr.port())
    } else {
        let (host, port) = authority
            .rsplit_once(':')
            .with_context(|| format!("node url without a port: {url}"))?;
        let port: u16 = port.parse().with_context(|| format!("port in {url}"))?;
        (host.to_string(), port)
    };
    let tls = if secure {
        Some(Arc::new(crate::link::tls_config(&config.tls_ca)?))
    } else {
        None
    };
    Ok((host, port, authority.to_string(), tls))
}

/// A value that goes into a header line: never empty, never a control
/// character, so a CR or LF cannot end the header and start another line or a
/// body (review M2).
fn validate_header_value(name: &str, value: &str) -> anyhow::Result<()> {
    if value.is_empty() {
        anyhow::bail!("{name} must not be empty in an HTTP header");
    }
    if let Some(bad) = value.chars().find(|c| c.is_control()) {
        anyhow::bail!(
            "{name} contains a control character {bad:?}; refused as an HTTP header value"
        );
    }
    Ok(())
}

/// The method and the path of the request line: a fixed token each, so no
/// space can shift the line's parts and no control character can end it.
fn validate_request_line(method: &str, path: &str) -> anyhow::Result<()> {
    if method.is_empty() || !method.chars().all(|c| c.is_ascii_uppercase()) {
        anyhow::bail!("invalid HTTP method {method:?}");
    }
    if !path.starts_with('/') || !path.chars().all(|c| c.is_ascii_graphic()) {
        anyhow::bail!("invalid HTTP path {path:?}");
    }
    Ok(())
}

struct Request {
    host: String,
    port: u16,
    tls: Option<Arc<rustls::ClientConfig>>,
    /// The request head; a body to send is named there by its
    /// `Content-Length`, and its bytes come from the caller's reader at
    /// `exchange_stream`.
    head: String,
    max_dump_bytes: u64,
    spool_dir: Option<PathBuf>,
    /// No read or write starts past this (scale-audit M16).
    deadline: Instant,
    /// Test hook: the response body ends after this many bytes.
    #[cfg(feature = "fault")]
    truncate_after: Option<u64>,
}

/// `REPL_SNAPSHOT_DEADLINE_MS` from now; one too large to represent is a
/// year out.
fn deadline_after(budget: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(budget)
        .unwrap_or_else(|| now + Duration::from_secs(365 * 24 * 60 * 60))
}

impl Request {
    fn new(
        config: &Config,
        url: &str,
        method: &str,
        path: &str,
        namespace: &str,
        database: &str,
        send_len: Option<u64>,
    ) -> anyhow::Result<Self> {
        let auth = base64(format!("{}:{}", config.surreal_user, config.surreal_pass).as_bytes());
        Self::new_with_auth_header(
            config,
            &format!("Basic {auth}"),
            url,
            method,
            path,
            namespace,
            database,
            send_len,
        )
    }

    fn new_json(
        config: &Config,
        url: &str,
        method: &str,
        path: &str,
        body: String,
    ) -> anyhow::Result<Self> {
        let (host, port, authority, tls) = parse_endpoint(config, url)?;
        validate_request_line(method, path)?;
        let len = body.len();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: application/json\r\n\
             Content-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}"
        );
        Ok(Self {
            host,
            port,
            tls,
            head,
            max_dump_bytes: config.max_dump_bytes,
            spool_dir: config.spool_dir.clone(),
            deadline: deadline_after(config.snapshot_deadline),
            #[cfg(feature = "fault")]
            truncate_after: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_auth_header(
        config: &Config,
        authorization: &str,
        url: &str,
        method: &str,
        path: &str,
        namespace: &str,
        database: &str,
        send_len: Option<u64>,
    ) -> anyhow::Result<Self> {
        let (host, port, authority, tls) = parse_endpoint(config, url)?;
        validate_request_line(method, path)?;
        validate_header_value("SURREAL_USER", &config.surreal_user)?;
        if config.surreal_user.contains(':') {
            anyhow::bail!("SURREAL_USER contains ':'; refused in Basic credentials");
        }
        validate_header_value("SURREAL_PASS", &config.surreal_pass)?;
        validate_header_value("Authorization", authorization)?;
        validate_header_value("surreal-ns", namespace)?;
        validate_header_value("surreal-db", database)?;
        let accept = if path == "/export" {
            "application/octet-stream"
        } else {
            "application/json"
        };
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: {authorization}\r\n\
             surreal-ns: {namespace}\r\nsurreal-db: {database}\r\nAccept: {accept}\r\n\
             Connection: close\r\n"
        );
        if let Some(len) = send_len {
            head.push_str(&format!(
                "Content-Type: text/plain\r\nContent-Length: {len}\r\n"
            ));
        }
        head.push_str("\r\n");
        Ok(Self {
            host,
            port,
            tls,
            head,
            max_dump_bytes: config.max_dump_bytes,
            spool_dir: config.spool_dir.clone(),
            deadline: deadline_after(config.snapshot_deadline),
            #[cfg(feature = "fault")]
            truncate_after: None,
        })
    }

    fn send(self) -> anyhow::Result<(u16, Vec<u8>)> {
        let mut body = Vec::new();
        let status = self.exchange_stream(None, |status, src| {
            copy_capped(src, &mut body, RESPONSE_MAX)?;
            Ok(status)
        })?;
        Ok((status, body))
    }

    fn send_import(self, body: &mut dyn Read) -> anyhow::Result<(u16, ImportOutcome)> {
        self.exchange_stream(Some(body), |status, body| {
            let outcome = read_import_response(body)?;
            Ok((status, outcome))
        })
    }

    fn recv_dump(self) -> anyhow::Result<Dump> {
        let where_ = format!("{}:{}", self.host, self.port);
        let max_bytes = self.max_dump_bytes;
        let mut dump = Dump::create(self.spool_dir.as_deref())?;
        let status = self.exchange_stream(None, |status, body| {
            copy_capped(body, &mut dump.file, max_bytes)?;
            Ok(status)
        })?;
        if status != 200 {
            let preview = lossy(&read_prefix(&mut dump.file)?);
            anyhow::bail!("export {where_}: HTTP {status}: {}", clip(&preview));
        }
        Ok(dump)
    }

    fn exchange_stream<T>(
        self,
        send: Option<&mut dyn Read>,
        read_body: impl FnOnce(u16, &mut dyn Read) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let where_ = format!("{}:{}", self.host, self.port);
        let tcp = connect_within(self.host.as_str(), self.port, CONNECT_TIMEOUT)
            .with_context(|| format!("connect {where_}"))?;
        // A second handle on the same socket, to set its timeouts from
        // inside a TLS stream's reads and writes.
        let sock = tcp.try_clone().context("clone socket")?;
        tcp.set_read_timeout(Some(IO_TIMEOUT))?;
        tcp.set_write_timeout(Some(IO_TIMEOUT))?;
        let deadline = self.deadline;
        match self.tls.clone() {
            Some(tls) => {
                let name = rustls::pki_types::ServerName::try_from(self.host.clone())
                    .context("tls server name")?;
                let conn = rustls::ClientConnection::new(tls, name).context("tls")?;
                let mut stream = Timed {
                    inner: rustls::StreamOwned::new(conn, tcp),
                    sock,
                    deadline,
                    timeout: None,
                };
                self.exchange(&mut stream, send, read_body)
            }
            None => {
                let mut stream = Timed {
                    inner: tcp,
                    sock,
                    deadline,
                    timeout: None,
                };
                self.exchange(&mut stream, send, read_body)
            }
        }
    }

    fn exchange<T>(
        &self,
        stream: &mut impl ReadWrite,
        send: Option<&mut dyn Read>,
        read_body: impl FnOnce(u16, &mut dyn Read) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        stream
            .write_all(self.head.as_bytes())
            .context("send request")?;
        if let Some(send) = send {
            copy_capped(send, stream, u64::MAX).context("send body")?;
        }
        stream.flush().context("flush request")?;
        let (status, head, leftover) = read_head(stream)?;
        let framing = Framing::of(&head)?;
        let raw = Cursor::new(leftover).chain(TolerantEof(stream));
        #[cfg(feature = "fault")]
        let raw = raw.take(self.truncate_after.unwrap_or(u64::MAX));
        let mut body = FramedReader::new(raw, framing);
        read_body(status, &mut body)
    }
}

fn deadline() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "the request's deadline passed",
    )
}

/// A socket timeout: `TimedOut`, or the `WouldBlock` some systems (macOS)
/// report for `SO_RCVTIMEO`.
fn timed_out(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

/// The stream under the request's deadline (scale-audit M16). No read or
/// write starts once the deadline has passed, and each gets the lesser of
/// `IO_TIMEOUT` and the time left, so a peer that trickles a byte at a time
/// cannot hold the copy lock, a build slot and a blocking thread past the
/// deadline, and a silent one fails within `IO_TIMEOUT`. `sock` is the same
/// socket `inner` reads and writes — a TLS stream reads it inside itself —
/// held to set its timeouts.
struct Timed<S> {
    inner: S,
    sock: TcpStream,
    deadline: Instant,
    /// The timeout last set on the socket; set again only when it changes.
    timeout: Option<Duration>,
}

impl<S> Timed<S> {
    /// Cut the socket's timeouts to the time left, or fail once none is.
    fn check(&mut self) -> std::io::Result<()> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(deadline());
        }
        let timeout = IO_TIMEOUT.min(left);
        if self.timeout != Some(timeout) {
            self.sock.set_read_timeout(Some(timeout))?;
            self.sock.set_write_timeout(Some(timeout))?;
            self.timeout = Some(timeout);
        }
        Ok(())
    }

    /// The inner call's result, with a socket timeout that fired at the
    /// deadline reported as the deadline.
    fn done(&self, result: std::io::Result<usize>) -> std::io::Result<usize> {
        match result {
            Err(err) if timed_out(&err) && Instant::now() >= self.deadline => Err(deadline()),
            other => other,
        }
    }
}

impl<S: Read> Read for Timed<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.check()?;
        let result = self.inner.read(buf);
        self.done(result)
    }
}

impl<S: Write> Write for Timed<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.check()?;
        let result = self.inner.write(buf);
        self.done(result)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// `TcpStream::connect_timeout` on each address `host` resolves to
/// (scale-audit M16): the first that connects wins.
fn connect_within(host: &str, port: u16, timeout: Duration) -> anyhow::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("resolve {host}:{port}"))?
        .collect();
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(tcp) => return Ok(tcp),
            Err(err) => last = Some(err),
        }
    }
    let err = last.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no address for the node")
    });
    Err(anyhow::Error::from(err))
}

struct TolerantEof<'a, R>(&'a mut R);

impl<R: Read> Read for TolerantEof<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buf) {
            Ok(n) => Ok(n),
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
            Err(err) => Err(err),
        }
    }
}

fn copy_capped(
    src: &mut (impl Read + ?Sized),
    dest: &mut impl Write,
    max_bytes: u64,
) -> anyhow::Result<()> {
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf).context("read body")?;
        if n == 0 {
            return Ok(());
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            anyhow::bail!("response body exceeds limit ({max_bytes} bytes)");
        }
        dest.write_all(&buf[..n]).context("write body")?;
    }
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

/// How a response's body is delimited (scale-audit M16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    /// `Transfer-Encoding: chunked`: the body ends at its zero-length chunk.
    Chunked,
    /// `Content-Length`: exactly this many bytes.
    Length(u64),
    /// No marker (HTTP/1.0 style): the body ends when the connection does.
    /// Nothing to check; a connection that ends early reads as a shorter
    /// body, as it always did.
    CloseDelimited,
}

impl Framing {
    /// From the response head's header lines; `chunked` wins over a length.
    fn of(head: &[u8]) -> anyhow::Result<Self> {
        let mut length = None;
        for line in String::from_utf8_lossy(head).lines().skip(1) {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("transfer-encoding") {
                if !value.eq_ignore_ascii_case("chunked") {
                    anyhow::bail!("unsupported transfer-encoding {value:?}");
                }
                return Ok(Self::Chunked);
            }
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.parse::<u64>().context("content-length")?);
            }
        }
        Ok(match length {
            Some(len) => Self::Length(len),
            None => Self::CloseDelimited,
        })
    }
}

fn truncated(what: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        format!("truncated response: {what}"),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chunk {
    /// Reading a chunk-size line.
    Size,
    /// This many bytes of data left.
    Data {
        left: u64,
    },
    /// A chunk's data was read in full; its CRLF comes next.
    AfterData,
    /// The zero-length chunk came; trailer lines until an empty one.
    Trailers,
    Done,
}

/// The body of a response under its framing: a reader that ends (`Ok(0)`)
/// only where the framing says the body ends. A connection that ends before
/// that is an error naming the truncation — never a shorter body. A source
/// that died mid-export, or a node that died mid-answer, used to read as a
/// clean end (scale-audit M16).
struct FramedReader<R> {
    inner: BufReader<R>,
    framing: Framing,
    /// Bytes still to come under `Framing::Length`.
    remaining: u64,
    chunk: Chunk,
}

impl<R: Read> FramedReader<R> {
    fn new(raw: R, framing: Framing) -> Self {
        let remaining = match framing {
            Framing::Length(len) => len,
            _ => 0,
        };
        Self {
            inner: BufReader::new(raw),
            framing,
            remaining,
            chunk: Chunk::Size,
        }
    }

    /// One line through `\n`, its `\r` trimmed. `None` at the connection's end.
    fn line(&mut self) -> std::io::Result<Option<String>> {
        let mut line: Vec<u8> = Vec::new();
        loop {
            let buf = self.inner.fill_buf()?;
            if buf.is_empty() {
                return Ok(None);
            }
            let Some(end) = buf.iter().position(|&b| b == b'\n') else {
                if line.len() + buf.len() > LINE_MAX {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "chunk line too long",
                    ));
                }
                line.extend_from_slice(buf);
                let len = buf.len();
                self.inner.consume(len);
                continue;
            };
            line.extend_from_slice(&buf[..end]);
            self.inner.consume(end + 1);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }

    fn read_chunked(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            match self.chunk {
                Chunk::Done => return Ok(0),
                Chunk::Size => {
                    let Some(line) = self.line()? else {
                        return Err(truncated("the connection ended before a chunk size"));
                    };
                    let size = line.split(';').next().unwrap_or("").trim();
                    let size = u64::from_str_radix(size, 16).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("chunk size {size:?}"),
                        )
                    })?;
                    self.chunk = if size == 0 {
                        Chunk::Trailers
                    } else {
                        Chunk::Data { left: size }
                    };
                }
                Chunk::Data { left } => {
                    let want = buf.len().min(left as usize);
                    let n = self.inner.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(truncated("the connection ended inside a chunk"));
                    }
                    self.chunk = if n as u64 == left {
                        Chunk::AfterData
                    } else {
                        Chunk::Data {
                            left: left - n as u64,
                        }
                    };
                    return Ok(n);
                }
                Chunk::AfterData => {
                    let Some(line) = self.line()? else {
                        return Err(truncated("the connection ended before a chunk's end"));
                    };
                    if !line.is_empty() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "chunk data not followed by CRLF",
                        ));
                    }
                    self.chunk = Chunk::Size;
                }
                Chunk::Trailers => {
                    let Some(line) = self.line()? else {
                        return Err(truncated(
                            "the connection ended before the chunked terminator",
                        ));
                    };
                    if line.is_empty() {
                        self.chunk = Chunk::Done;
                    }
                }
            }
        }
    }

    fn read_length(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let want = buf.len().min(self.remaining as usize);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            let Framing::Length(total) = self.framing else {
                unreachable!("read_length runs only under a length");
            };
            return Err(truncated(format!(
                "the connection ended with {} of {total} bytes to come",
                self.remaining
            )));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

impl<R: Read> Read for FramedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.framing {
            Framing::Chunked => self.read_chunked(buf),
            Framing::Length(_) => self.read_length(buf),
            Framing::CloseDelimited => self.inner.read(buf),
        }
    }
}

/// The status, the head's lines and whatever of the body came with them.
fn read_head(stream: &mut impl Read) -> anyhow::Result<(u16, Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => anyhow::bail!("response has no header end"),
            Ok(n) => n,
            Err(err) => return Err(err).context("read response"),
        };
        buf.extend_from_slice(&chunk[..n]);
        if let Some(split) = header_end(&buf) {
            let status = status_of(&buf[..split])?;
            return Ok((status, buf[..split].to_vec(), buf[split + 4..].to_vec()));
        }
        if buf.len() > HEAD_MAX {
            anyhow::bail!("response headers too large");
        }
    }
}

fn header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn status_of(head: &[u8]) -> anyhow::Result<u16> {
    String::from_utf8_lossy(head)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .context("response status")
}

#[cfg(test)]
fn parse(raw: &[u8]) -> anyhow::Result<(u16, Vec<u8>)> {
    let split = header_end(raw).context("response has no header end")?;
    let status = status_of(&raw[..split])?;
    Ok((status, raw[split + 4..].to_vec()))
}

/// The dump's first bytes, from its own handle, rewound.
fn read_prefix(dump: &mut File) -> anyhow::Result<Vec<u8>> {
    dump.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0u8; 400];
    let n = dump.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

fn lossy(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

fn clip(text: &str) -> &str {
    let end = text
        .char_indices()
        .nth(400)
        .map(|(at, _)| at)
        .unwrap_or(text.len());
    &text[..end]
}

fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_import_fails_on_any_error_but_an_implied_element_field() {
        let ok = r#"[{"result":null,"status":"OK","time":"1µs"}]"#;
        assert!(!super::import_failed(ok));
        let element = r#"[{"result":null,"status":"OK","time":"1µs"},{"result":"The field 'rids[*]' already exists","status":"ERR","time":"1µs"}]"#;
        assert!(
            !super::import_failed(element),
            "SurrealDB's own re-declared element field"
        );
        let edges = r#"[{"result":"The field 'in' already exists","status":"ERR","time":"1µs"},{"result":"The field 'out' already exists","status":"ERR","time":"1µs"}]"#;
        assert!(
            !super::import_failed(edges),
            "a relation table's own in and out (step 13)"
        );
        let field = r#"[{"result":"The field 'rids' already exists","status":"ERR","time":"1µs"}]"#;
        assert!(super::import_failed(field));
        let inner =
            r#"[{"result":"The field 'inbound' already exists","status":"ERR","time":"1µs"}]"#;
        assert!(super::import_failed(inner));
        let data =
            r#"[{"result":"Database record `row:1` already exists","status":"ERR","time":"1µs"}]"#;
        assert!(super::import_failed(data));
        assert!(super::import_failed(r#"not json "status":"ERR""#));
    }

    use std::io::{BufReader, Read, Seek, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    use super::{base64, export, header_end, import, parse, version, Dump, Request};
    use crate::config::Config;

    #[tokio::test]
    async fn version_refuses_body_past_response_cap() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            if stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n").is_err() {
                return;
            }
            let chunk = vec![b'a'; 64 * 1024];
            // Send 12 MiB, exceeding the 8 MiB response cap.
            for _ in 0..192 {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
        let url = format!("http://{addr}");
        let err = version(&Config::from_env(), &url)
            .await
            .expect_err("body past response cap must be refused");
        let _ = server.join();
        let text = format!("{err:#}");
        assert!(
            text.contains("exceeds limit") || text.contains("too large"),
            "{text}"
        );
    }

    /// Review M2: `namespace`, `database`, the credentials and the
    /// authorization header reach the wire as header lines, so a CR, LF, NUL
    /// or other control character in any of them is refused before a request
    /// is built.
    #[test]
    fn request_refuses_header_injection_and_control_chars() {
        let config = Config::from_env();
        for bad in [
            "search\r\nX-Injected: 1",
            "search\nX-Injected: 1",
            "search\rX-Injected: 1",
            "search\0tail",
            "",
        ] {
            assert!(
                Request::new(
                    &config,
                    "http://127.0.0.1:8000",
                    "GET",
                    "/export",
                    bad,
                    "db1",
                    None
                )
                .is_err(),
                "namespace {bad:?} must be refused"
            );
            assert!(
                Request::new(
                    &config,
                    "http://127.0.0.1:8000",
                    "GET",
                    "/export",
                    "search",
                    bad,
                    None
                )
                .is_err(),
                "database {bad:?} must be refused"
            );
            assert!(
                Request::new_with_auth_header(
                    &config,
                    bad,
                    "http://127.0.0.1:8000",
                    "POST",
                    "/import",
                    "search",
                    "db1",
                    None,
                )
                .is_err(),
                "authorization {bad:?} must be refused"
            );
        }
        let mut bad_user = config.clone();
        bad_user.surreal_user = "venus\r\nX-Injected: 1".into();
        assert!(
            Request::new(
                &bad_user,
                "http://127.0.0.1:8000",
                "GET",
                "/export",
                "search",
                "db1",
                None,
            )
            .is_err(),
            "SURREAL_USER with CR/LF must be refused at Request::new"
        );
        let mut bad_pass = config;
        bad_pass.surreal_pass = "secret\nline".into();
        assert!(
            Request::new(
                &bad_pass,
                "http://127.0.0.1:8000",
                "GET",
                "/export",
                "search",
                "db1",
                None,
            )
            .is_err(),
            "SURREAL_PASS with LF must be refused at Request::new"
        );
    }

    #[test]
    fn request_parses_bracketed_ipv6_authority() {
        let config = Config::from_env();
        let req = Request::new(
            &config,
            "http://[::1]:8000",
            "GET",
            "/version",
            "search",
            "main",
            None,
        )
        .expect("bracketed IPv6 URL");
        assert_eq!(req.host, "::1");
        assert_eq!(req.port, 8000);
        assert!(
            rustls::pki_types::ServerName::try_from(req.host.clone()).is_ok(),
            "host must be a valid TLS ServerName: {}",
            req.host
        );
    }

    /// scale-audit L1: no request to a node off loopback on a plaintext url
    /// or on the default password; the refusal names the node and the fix.
    #[test]
    fn request_refuses_a_node_off_loopback() {
        let config = Config::from_env();
        for url in [
            "http://10.0.0.5:8000",
            "ws://10.0.0.5:8000",
            "http://node-1:8000",
        ] {
            let err = Request::new(&config, url, "GET", "/version", "search", "main", None)
                .err()
                .expect("a node off loopback on a plaintext url");
            let text = format!("{err:#}");
            assert!(
                text.contains(url) && text.contains("off loopback") && text.contains("wss://"),
                "{text}"
            );
        }
        let err = Request::new(
            &config,
            "https://10.0.0.5:8000",
            "GET",
            "/version",
            "search",
            "main",
            None,
        )
        .err()
        .expect("a node off loopback on the default password");
        let text = format!("{err:#}");
        assert!(
            text.contains("SURREAL_PASS") && !text.contains("plaintext"),
            "{text}"
        );
        let own =
            crate::config::Config::from_lookup(|k| (k == "SURREAL_PASS").then(|| "s3cret".into()));
        if let Err(err) = Request::new(
            &own,
            "https://10.0.0.5:8000",
            "GET",
            "/version",
            "search",
            "main",
            None,
        ) {
            let text = format!("{err:#}");
            assert!(
                !text.contains("off loopback"),
                "a password of one's own is not refused by L1: {text}"
            );
        }
    }

    #[test]
    fn dump_lines_refuse_use_define_user_and_remove() {
        for bad in [
            "USE NS other DB main;",
            "  use db evil;",
            "DEFINE USER evil ON ROOT PASSWORD 'x' ROLES OWNER;",
            "define   user  evil on namespace password 'x';",
            "REMOVE DATABASE main;",
            "  remove table _repl;",
        ] {
            super::validate_dump_line(bad).expect_err(bad);
        }
        for ok in [
            "",
            "   ",
            "-- USE NS other;",
            "OPTION IMPORT;",
            "DEFINE TABLE doc SCHEMAFULL;",
            "INSERT INTO doc { id: doc:1, note: 'USE NS other' };",
            "BEGIN TRANSACTION;",
            "COMMIT TRANSACTION;",
        ] {
            super::validate_dump_line(ok).expect(ok);
        }
    }

    #[test]
    fn basic_auth_encodes() {
        assert_eq!(base64(b"venus:venus"), "dmVudXM6dmVudXM=");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }

    #[test]
    fn response_splits_status_and_body() {
        let (status, body) = parse(b"HTTP/1.0 200 OK\r\nserver: x\r\n\r\nOPTION IMPORT;").unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"OPTION IMPORT;");
    }

    #[test]
    fn header_end_can_span_a_chunk_boundary() {
        let mut buf = Vec::from(&b"HTTP/1.0 200 OK\r\n\r"[..]);
        assert!(header_end(&buf).is_none());
        buf.extend_from_slice(b"\nOPTION");
        assert_eq!(header_end(&buf), Some(15));
    }

    #[test]
    fn dump_file_is_removed_on_drop() {
        let dump = dump_with(b"OPTION IMPORT;");
        let path = dump.path();
        let dir = path.parent().unwrap().to_path_buf();
        assert!(path.exists());
        assert_eq!(dump.len(), 14);
        drop(dump);
        assert!(!path.exists(), "dump file left behind");
        assert!(!dir.exists(), "dump directory left behind");
    }

    /// A dump holding `bytes`, as an export leaves one: written through the
    /// handle and rewound.
    fn dump_with(bytes: &[u8]) -> Dump {
        let mut dump = Dump::create(None).expect("dump");
        dump.file.write_all(bytes).unwrap();
        dump.file.seek(std::io::SeekFrom::Start(0)).unwrap();
        dump
    }

    /// Export copies a body that arrives in small chunks into a file. Import
    /// sends that file with Content-Length and deletes it.
    #[tokio::test]
    async fn export_streams_to_a_file_and_import_streams_it_back() {
        let sql = format!("OPTION IMPORT;\n{}", "row\n".repeat(8_000));
        assert!(sql.len() > 32_000, "body must span several copy buffers");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let posted = std::sync::mpsc::channel();
        let tx = posted.0;
        let body = sql.clone();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (head, _) = read_request(&mut stream);
            assert!(
                String::from_utf8_lossy(&head).contains("GET /export"),
                "{}",
                String::from_utf8_lossy(&head)
            );
            let resp = [
                b"HTTP/1.0 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n".as_slice(),
                body.as_bytes(),
            ]
            .concat();
            for chunk in resp.chunks(17) {
                stream.write_all(chunk).unwrap();
                stream.flush().unwrap();
            }
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            let (signin_head, _) = read_request(&mut stream);
            assert!(
                String::from_utf8_lossy(&signin_head).contains("POST /signin"),
                "{}",
                String::from_utf8_lossy(&signin_head)
            );
            stream
                .write_all(b"HTTP/1.0 200 OK\r\n\r\n{\"code\":200,\"token\":\"ns-tok\"}")
                .unwrap();
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            let (head, got) = read_request(&mut stream);
            tx.send((head, got)).unwrap();
            stream
                .write_all(b"HTTP/1.0 200 OK\r\n\r\n{\"status\":\"OK\"}")
                .unwrap();
        });

        let url = format!("http://{addr}");
        let config = Config::from_env();
        let dump = export(&config, &url, "search", "db1")
            .await
            .expect("export");
        let path = dump.path();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), sql);
        import(&config, &url, "search", "db1", dump)
            .await
            .expect("import");
        assert!(!path.exists(), "import left the dump file");

        let (head, got) = posted.1.recv().expect("import request");
        let head = String::from_utf8_lossy(&head);
        assert!(head.contains("POST /import"), "{head}");
        assert!(head.contains("Authorization: Bearer ns-tok"), "{head}");
        assert!(
            head.contains(&format!("Content-Length: {}", sql.len())),
            "{head}"
        );
        assert_eq!(got, sql.as_bytes());
    }

    #[tokio::test]
    async fn import_error_does_not_echo_node_response_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.0 200 OK\r\n\r\n{\"code\":200,\"token\":\"ns-tok\"}")
                .unwrap();
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            let resp = concat!(
                "HTTP/1.0 200 OK\r\n\r\n",
                r#"[{"result":null,"status":"OK"},{"result":"SENSITIVE_ROW_PAYLOAD_12345","status":"ERR"}]"#,
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let dump = dump_with(b"OPTION IMPORT;\n");
        let url = format!("http://{addr}");
        let err = import(&Config::from_env(), &url, "search", "db1", dump)
            .await
            .expect_err("import with ERR item must fail");
        let _ = server.join();
        let text = format!("{err:#}");
        assert!(text.contains("HTTP 200"), "{text}");
        assert!(
            !text.contains("SENSITIVE_ROW_PAYLOAD_12345"),
            "import error must not echo raw node response payload: {text}"
        );
    }

    #[tokio::test]
    async fn export_http_error_deletes_the_file() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            let resp = b"HTTP/1.0 500 ERR\r\n\r\nno space";
            for chunk in resp.chunks(3) {
                stream.write_all(chunk).unwrap();
                stream.flush().unwrap();
            }
        });
        let url = format!("http://{addr}");
        let err = export(&Config::from_env(), &url, "search", "db1")
            .await
            .expect_err("500");
        let text = format!("{err:#}");
        assert!(text.contains("500"), "{text}");
        assert!(text.contains("no space"), "{text}");
    }

    fn read_request(stream: &mut impl Read) -> (Vec<u8>, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 512];
        loop {
            let n = stream.read(&mut tmp).unwrap();
            assert!(n > 0, "eof before request headers");
            buf.extend_from_slice(&tmp[..n]);
            let Some(split) = header_end(&buf) else {
                continue;
            };
            let head = buf[..split].to_vec();
            let mut body = buf[split + 4..].to_vec();
            if let Some(len) = content_length(&head) {
                while body.len() < len {
                    let n = stream.read(&mut tmp).unwrap();
                    assert!(n > 0, "eof before Content-Length");
                    body.extend_from_slice(&tmp[..n]);
                }
                body.truncate(len);
            } else {
                body.clear();
            }
            return (head, body);
        }
    }

    fn content_length(head: &[u8]) -> Option<usize> {
        String::from_utf8_lossy(head).lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse().ok()
            } else {
                None
            }
        })
    }

    /// A sign-in's answer: a token, with its exact length (the client reads
    /// `Content-Length` bytes and no more).
    fn signin_response() -> Vec<u8> {
        const BODY: &str = "{\"token\":\"t\"}";
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{BODY}",
            BODY.len()
        )
        .into_bytes()
    }

    /// Answer one request the way SurrealDB 2.7.0 does (the M16 probe): an
    /// `HTTP/1.1` request gets a chunked body, an `HTTP/1.0` request a
    /// close-delimited one. Only the first `cut` bytes of `body` are sent,
    /// then the connection ends without the chunked terminator — a source
    /// that dies mid-body. Returns the request line.
    fn reply_like_surrealdb(stream: &mut std::net::TcpStream, body: &[u8], cut: usize) -> String {
        let (head, _) = read_request(stream);
        let line = String::from_utf8_lossy(&head)
            .lines()
            .next()
            .unwrap_or("")
            .to_string();
        let cut = cut.min(body.len());
        if line.ends_with("HTTP/1.1") {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            stream
                .write_all(format!("{:x}\r\n", body.len()).as_bytes())
                .unwrap();
        } else {
            stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
        }
        stream.write_all(&body[..cut]).unwrap();
        stream.flush().unwrap();
        line
    }

    /// scale-audit M16: `GET /export` has no Content-Length, so a source that
    /// dies mid-body used to read as a clean end — the dump was a prefix of
    /// the export and the import of it succeeded. The request is HTTP/1.1
    /// now, the answer is chunked, and a body that ends before the chunked
    /// terminator fails the export.
    #[tokio::test]
    async fn export_fails_when_the_source_ends_mid_body() {
        let body: Vec<u8> = b"OPTION IMPORT;\n"
            .iter()
            .cycle()
            .take(9_000)
            .copied()
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sent = body.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let line = reply_like_surrealdb(&mut stream, &sent, 4_000);
            drop(stream);
            line
        });
        let url = format!("http://{addr}");
        let err = export(&Config::from_env(), &url, "search", "db1")
            .await
            .expect_err("a source that ends mid-body must fail the export");
        let line = server.join().unwrap();
        assert!(
            line.ends_with("HTTP/1.1"),
            "the request is HTTP/1.1: {line}"
        );
        let text = format!("{err:#}");
        assert!(text.contains("truncat"), "{text}");
    }

    /// scale-audit M16: a response with `Content-Length` whose body ends
    /// early is a failure, not a shorter dump.
    #[tokio::test]
    async fn export_fails_on_a_short_content_length_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 1000\r\n\r\n")
                .unwrap();
            stream.write_all(b"OPTION IM").unwrap();
            drop(stream);
        });
        let url = format!("http://{addr}");
        let err = export(&Config::from_env(), &url, "search", "db1")
            .await
            .expect_err("a body shorter than its Content-Length must fail the export");
        let _ = server.join();
        let text = format!("{err:#}");
        assert!(text.contains("1000"), "{text}");
    }

    /// scale-audit E10 (M16): an import answer that ends before the closing
    /// bracket is a truncated transfer, not a list of successes.
    #[test]
    fn import_failed_is_true_for_a_truncated_array() {
        let item = r#"{"result":null,"status":"OK","time":"1us"}"#;
        assert!(super::import_failed(""));
        assert!(super::import_failed("["), "an array with no end");
        assert!(
            super::import_failed(&format!("[{item}")),
            "no closing bracket"
        );
        assert!(
            super::import_failed(&format!("[{item},")),
            "a comma, then nothing"
        );
        let cut = format!("[{item},{{\"result\":");
        assert!(super::import_failed(&cut), "an item cut in half");
        assert!(super::import_failed(&format!("[{item},{item}")));
        // Complete answers are not failures: the list ended.
        assert!(
            !super::import_failed("[]"),
            "an empty dump imports to an empty list"
        );
        assert!(!super::import_failed(&format!("[{item}]")));
        assert!(!super::import_failed(&format!("[{item},{item}]")));
        assert!(super::import_failed(r#"[{"result":"x","status":"ERR"}]"#));
    }

    /// scale-audit M16: the node's answer to the import ends mid-body (the
    /// node dies, a proxy closes). The import must fail, not pass as a
    /// success of the statements whose answers arrived.
    #[tokio::test]
    async fn import_fails_when_the_answer_ends_mid_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let answer = r#"{"result":null,"status":"OK","time":"1µs"}"#.as_bytes().to_vec();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            stream.write_all(&signin_response()).unwrap();
            drop(stream);
            let (mut stream, _) = listener.accept().unwrap();
            let mut body = vec![b'['];
            body.extend_from_slice(&answer);
            reply_like_surrealdb(&mut stream, &body, body.len());
            drop(stream);
        });
        let dump = dump_with(b"OPTION IMPORT;\n");
        let url = format!("http://{addr}");
        let err = import(&Config::from_env(), &url, "search", "db1", dump)
            .await
            .expect_err("an answer that ends mid-body must fail the import");
        let _ = server.join();
        let text = format!("{err:#}");
        assert!(text.contains("import"), "{text}");
    }

    /// scale-audit E18 (M16): a TLS node that dies mid-body — the connection
    /// ends without `close_notify` — fails the export and the import, as a
    /// plaintext one does. The certificate is made with `openssl` as in
    /// `layout::tests`.
    #[tokio::test]
    async fn a_tls_node_that_dies_mid_body_fails_the_export_and_the_import() {
        let dir = std::env::temp_dir().join(format!("surrealastic-m16-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        let made = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
                "-days",
                "1",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1,DNS:localhost",
                "-addext",
                "basicConstraints=CA:FALSE",
                "-addext",
                "keyUsage=digitalSignature,keyEncipherment",
                "-addext",
                "extendedKeyUsage=serverAuth",
            ])
            .output()
            .expect("openssl");
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let cert_pem = std::fs::read(&cert_path).unwrap();
        let key_pem = std::fs::read(&key_path).unwrap();
        let certs: Vec<_> = rustls_pemfile::certs(&mut BufReader::new(cert_pem.as_slice()))
            .collect::<Result<_, _>>()
            .unwrap();
        let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem.as_slice()))
            .unwrap()
            .expect("private key");
        let provider = rustls::crypto::ring::default_provider();
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.into())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let export_body: Vec<u8> = b"OPTION IMPORT;\n"
            .iter()
            .cycle()
            .take(6_000)
            .copied()
            .collect();
        let server = thread::spawn(move || {
            // 1. the export, cut mid-body; 2. the sign-in; 3. the import's
            // answer, cut after one whole item.
            const EXPORT_CUT: usize = 3_000;
            for _ in 0..3 {
                let (tcp, _) = listener.accept().unwrap();
                let conn = rustls::ServerConnection::new(Arc::clone(&server_cfg)).unwrap();
                let mut stream = rustls::StreamOwned::new(conn, tcp);
                let (head, _) = read_request(&mut stream);
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                if line.starts_with("POST /signin") {
                    stream.write_all(&signin_response()).unwrap();
                    stream.flush().unwrap();
                    continue;
                }
                let body: Vec<u8> = if line.starts_with("GET /export") {
                    export_body.clone()
                } else {
                    let mut body = vec![b'['];
                    body.extend_from_slice(
                        r#"{"result":null,"status":"OK","time":"1µs"}"#.as_bytes(),
                    );
                    body
                };
                let cut = if line.starts_with("GET /export") {
                    EXPORT_CUT
                } else {
                    body.len()
                };
                if line.ends_with("HTTP/1.1") {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                        .unwrap();
                    stream
                        .write_all(format!("{:x}\r\n", body.len()).as_bytes())
                        .unwrap();
                } else {
                    stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
                }
                stream.write_all(&body[..cut.min(body.len())]).unwrap();
                stream.flush().unwrap();
                // The node dies: a FIN, no close_notify.
                let _ = stream.get_ref().shutdown(std::net::Shutdown::Write);
                drop(stream);
            }
        });
        let cert = cert_path.to_str().unwrap().to_string();
        let config = Config::from_lookup(move |k| (k == "REPL_TLS_CA").then(|| cert.clone()));
        let url = format!("https://{addr}");
        let err = export(&config, &url, "search", "db1")
            .await
            .expect_err("a TLS source that dies mid-body must fail the export");
        let text = format!("{err:#}");
        assert!(text.contains("truncat"), "{text}");
        let dump = dump_with(b"OPTION IMPORT;\n");
        let err = import(&config, &url, "search", "db1", dump)
            .await
            .expect_err("a TLS node that dies mid-answer must fail the import");
        let _ = server.join();
        let text = format!("{err:#}");
        assert!(text.contains("import"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// scale-audit M16: the dump is a file this process alone can read, in a
    /// directory this process alone can reach — not a predictable name in
    /// the shared temp directory — and both are gone when the dump is.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_dump_is_private_to_this_process() {
        use std::os::unix::fs::PermissionsExt;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_request(&mut stream);
                stream
                    .write_all(b"HTTP/1.0 200 OK\r\n\r\nOPTION IMPORT;\n")
                    .unwrap();
                drop(stream);
            }
        });
        let url = format!("http://{addr}");
        let config = Config::from_env();
        let first = export(&config, &url, "search", "db1")
            .await
            .expect("export");
        let second = export(&config, &url, "search", "db2")
            .await
            .expect("export");
        let _ = server.join();
        let dir = first.path().parent().unwrap().to_path_buf();
        let dir_2 = second.path().parent().unwrap().to_path_buf();
        assert_ne!(dir, dir_2, "two dumps share a directory");
        assert_ne!(
            dir,
            std::env::temp_dir(),
            "the dump is a predictable name in the shared temp directory"
        );
        let file_mode = std::fs::metadata(first.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "the dump's mode");
        assert_eq!(dir_mode, 0o700, "the dump directory's mode");
        let dir_2_clone = dir_2.clone();
        drop(first);
        drop(second);
        assert!(!dir.exists(), "the dump directory is left behind");
        assert!(
            !dir_2_clone.exists(),
            "the second dump directory is left behind"
        );
    }

    /// scale-audit M16: a source that trickles a byte at a time passes the
    /// per-read timeout forever. `REPL_SNAPSHOT_DEADLINE_MS` ends the export.
    #[tokio::test]
    async fn export_stops_at_the_snapshot_deadline_against_a_trickling_source() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
            // One byte every 40 ms for 3 s — far past the 300 ms deadline —
            // or until the client hangs up. Bounded, so a transport without
            // the deadline ends this test instead of hanging it.
            for _ in 0..75 {
                if stream
                    .write_all(b"x")
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(40));
            }
        });
        let config =
            Config::from_lookup(|k| (k == "REPL_SNAPSHOT_DEADLINE_MS").then(|| "300".into()));
        let url = format!("http://{addr}");
        let started = std::time::Instant::now();
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            export(&config, &url, "search", "db1"),
        )
        .await
        .expect("the export must end at the deadline, not trickle forever");
        let text = format!("{:#}", out.expect_err("the deadline must fail the export"));
        let _ = server.join();
        assert!(text.contains("deadline"), "{text}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the export ran for {:?}",
            started.elapsed()
        );
    }
}

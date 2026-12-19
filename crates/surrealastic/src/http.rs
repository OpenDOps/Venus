//! `GET /export` and `POST /import` on one SurrealDB node. The SDK's WebSocket
//! engine has neither, and the client stays on `protocol-ws`, so this is a
//! minimal HTTP/1.0 client: one request per connection. Export writes the
//! response body to a temporary file as it arrives. Import sends from that
//! file with `Content-Length` and then deletes it. `https://` and `wss://`
//! nodes use `rustls` with the configured CA.
//! SPDX-License-Identifier: MIT OR Apache-2.0

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;

use crate::config::Config;

const IO_TIMEOUT: Duration = Duration::from_secs(120);
const HEAD_MAX: usize = 64 * 1024;
const RESPONSE_MAX: u64 = 8 * 1024 * 1024;

static DUMP_N: AtomicU64 = AtomicU64::new(1);

/// On-disk SurrealQL dump. Removed when dropped.
#[derive(Debug)]
pub(crate) struct Dump {
    path: PathBuf,
}

impl Dump {
    pub(crate) fn len(&self) -> u64 {
        std::fs::metadata(&self.path)
            .map(|meta| meta.len())
            .unwrap_or(0)
    }
}

impl Drop for Dump {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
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
/// temporary file; the dump is not held in memory.
pub(crate) async fn export(
    config: &Config,
    url: &str,
    namespace: &str,
    database: &str,
) -> anyhow::Result<Dump> {
    let request = Request::new(config, url, "GET", "/export", namespace, database, None)?;
    tokio::task::spawn_blocking(move || request.recv_dump())
        .await
        .context("export task")?
}

/// Run an export's SurrealQL against `database`. Any statement error fails it.
/// The dump file is deleted when this returns.
pub(crate) async fn import(
    config: &Config,
    url: &str,
    namespace: &str,
    database: &str,
    dump: Dump,
) -> anyhow::Result<()> {
    validate_dump_file(&dump.path)?;
    let token = signin_namespace(
        config,
        url,
        namespace,
        &config.import_user,
        config.import_password(),
    )
    .await?;
    let len = std::fs::metadata(&dump.path)
        .with_context(|| format!("dump {}", dump.path.display()))?
        .len();
    let request = Request::new_with_auth_header(
        config,
        &format!("Bearer {token}"),
        url,
        "POST",
        "/import",
        namespace,
        database,
        Some((dump.path.clone(), len)),
    )?;
    let (status, outcome) = tokio::task::spawn_blocking(move || {
        let result = request.send_import();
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
/// posting peer data to `/import` (review H5).
fn validate_dump_file(path: &Path) -> anyhow::Result<()> {
    let file = File::open(path).with_context(|| format!("open dump {}", path.display()))?;
    for (index, line) in BufReader::new(file).lines().enumerate() {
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
/// on any `ERR`.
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
                None | Some(b']') => break,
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
        failed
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
    head: String,
    send: Option<PathBuf>,
    max_dump_bytes: u64,
}

impl Request {
    fn new(
        config: &Config,
        url: &str,
        method: &str,
        path: &str,
        namespace: &str,
        database: &str,
        send: Option<(PathBuf, u64)>,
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
            send,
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
            "{method} {path} HTTP/1.0\r\nHost: {authority}\r\nAccept: application/json\r\n\
             Content-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}"
        );
        Ok(Self {
            host,
            port,
            tls,
            head,
            send: None,
            max_dump_bytes: config.max_dump_bytes,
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
        send: Option<(PathBuf, u64)>,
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
            "{method} {path} HTTP/1.0\r\nHost: {authority}\r\nAuthorization: {authorization}\r\n\
             surreal-ns: {namespace}\r\nsurreal-db: {database}\r\nAccept: {accept}\r\n\
             Connection: close\r\n"
        );
        if let Some((_, len)) = &send {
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
            send: send.map(|(path, _)| path),
            max_dump_bytes: config.max_dump_bytes,
        })
    }

    fn send(self) -> anyhow::Result<(u16, Vec<u8>)> {
        let mut body = Vec::new();
        let status = self.exchange_to(&mut body, RESPONSE_MAX)?;
        Ok((status, body))
    }

    fn send_import(self) -> anyhow::Result<(u16, ImportOutcome)> {
        self.exchange_stream(|status, body| {
            let outcome = read_import_response(body)?;
            Ok((status, outcome))
        })
    }

    fn recv_dump(self) -> anyhow::Result<Dump> {
        let where_ = format!("{}:{}", self.host, self.port);
        let max_bytes = self.max_dump_bytes;
        let dump = Dump { path: dump_path() };
        let status = {
            let mut file = File::create(&dump.path).context("create dump")?;
            self.exchange_to(&mut file, max_bytes)?
        };
        if status != 200 {
            let preview = lossy(&read_prefix(&dump.path)?);
            anyhow::bail!("export {where_}: HTTP {status}: {}", clip(&preview));
        }
        Ok(dump)
    }

    fn exchange_to(self, dest: &mut impl Write, max_bytes: u64) -> anyhow::Result<u16> {
        self.exchange_stream(|status, body| {
            copy_capped(body, dest, max_bytes)?;
            Ok(status)
        })
    }

    fn exchange_stream<T>(
        self,
        read_body: impl FnOnce(u16, &mut dyn Read) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let tcp = TcpStream::connect((self.host.as_str(), self.port))
            .with_context(|| format!("connect {}:{}", self.host, self.port))?;
        tcp.set_read_timeout(Some(IO_TIMEOUT))?;
        tcp.set_write_timeout(Some(IO_TIMEOUT))?;
        match self.tls.clone() {
            Some(tls) => {
                let name = rustls::pki_types::ServerName::try_from(self.host.clone())
                    .context("tls server name")?;
                let conn = rustls::ClientConnection::new(tls, name).context("tls")?;
                let mut stream = rustls::StreamOwned::new(conn, tcp);
                self.exchange(&mut stream, read_body)
            }
            None => {
                let mut stream = tcp;
                self.exchange(&mut stream, read_body)
            }
        }
    }

    fn exchange<T>(
        &self,
        stream: &mut impl ReadWrite,
        read_body: impl FnOnce(u16, &mut dyn Read) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        stream
            .write_all(self.head.as_bytes())
            .context("send request")?;
        if let Some(path) = &self.send {
            let mut file = File::open(path).context("open dump")?;
            std::io::copy(&mut file, stream).context("send body")?;
        }
        stream.flush().context("flush request")?;
        let (status, leftover) = read_head(stream)?;
        let mut body = std::io::Cursor::new(leftover).chain(TolerantEof(stream));
        read_body(status, &mut body)
    }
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

fn dump_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "surrealastic-{}-{}.surql",
        std::process::id(),
        DUMP_N.fetch_add(1, Ordering::Relaxed)
    ))
}

fn read_head(stream: &mut impl Read) -> anyhow::Result<(u16, Vec<u8>)> {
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
            return Ok((status, buf[split + 4..].to_vec()));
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

fn read_prefix(path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut file = File::open(path).context("read dump")?;
    let mut buf = vec![0u8; 400];
    let n = file.read(&mut buf)?;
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

    use std::io::{Read, Write};
    use std::net::TcpListener;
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
        let dump = Dump {
            path: super::dump_path(),
        };
        std::fs::write(&dump.path, b"OPTION IMPORT;").unwrap();
        let path = dump.path.clone();
        assert!(path.exists());
        drop(dump);
        assert!(!path.exists(), "dump file left behind");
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
        let path = dump.path.clone();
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

        let dump = Dump {
            path: super::dump_path(),
        };
        std::fs::write(&dump.path, b"OPTION IMPORT;\n").unwrap();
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

    fn read_request(stream: &mut std::net::TcpStream) -> (Vec<u8>, Vec<u8>) {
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
}

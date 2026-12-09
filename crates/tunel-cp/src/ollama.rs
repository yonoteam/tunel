//! The only client of Ollama's HTTP API in this crate.
//!
//! Written directly over `std::net::TcpStream` and bounded three ways: a deadline
//! on each request, a ceiling on the response, and `Connection: close` so the
//! end of a body is the end of the stream. The same client reads Ollama's
//! cloud catalogue on ollama.com, over TLS.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use openssl::ssl::{HandshakeError, SslConnector, SslMethod, SslStream};
use openssl::x509::X509;

/// Where Ollama listens on this computer.
pub const OLLAMA_URL: &str = "http://127.0.0.1:11434";

/// A debug-build override of [`OLLAMA_URL`], so tests never touch a real
/// Ollama. A release build never reads it.
pub const TEST_ONLY_OLLAMA_URL_ENV: &str = "TUNEL_TEST_OLLAMA_URL";

/// Ollama's catalogue of the models it serves from its cloud. Reading it needs
/// no key.
pub const OLLAMA_CATALOG_URL: &str = "https://ollama.com/api/tags";

/// A debug-build override of [`OLLAMA_CATALOG_URL`]. Unset, a debug build
/// reads no catalogue at all, so no test reaches ollama.com. A release build
/// never reads it.
pub const TEST_ONLY_OLLAMA_CATALOG_URL_ENV: &str = "TUNEL_TEST_OLLAMA_CATALOG_URL";

/// The limit for the whole catalogue read: the name lookup, the connect, the
/// TLS handshake and the body. Past it the catalogue counts as unread and only
/// the local list is offered.
pub const OLLAMA_CATALOG_TIMEOUT: Duration = Duration::from_secs(4);

/// A vendored OpenSSL finds no certificate authorities by itself, so these
/// files are tried in order, after `SSL_CERT_FILE`.
const CA_BUNDLES: [&str; 2] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
];

/// Connect and read deadline for `/api/tags`, `/api/show` and `/api/ps`.
pub const OLLAMA_TIMEOUT: Duration = Duration::from_secs(3);

/// Deadline for loading a local model into memory. The control plane's
/// startup deadline keeps running while the shim waits for the load.
pub const OLLAMA_LOAD_TIMEOUT: Duration = Duration::from_secs(20);

/// The largest body read. A longer answer is not an Ollama listing.
pub const OLLAMA_MAX_BODY: usize = 1024 * 1024;

/// Room for a response head beyond the body ceiling.
const HEAD_SLACK: usize = 16 * 1024;

pub fn base_url() -> String {
    if cfg!(debug_assertions) {
        if let Ok(url) = std::env::var(TEST_ONLY_OLLAMA_URL_ENV) {
            if !url.trim().is_empty() {
                return url;
            }
        }
    }
    OLLAMA_URL.to_string()
}

pub fn catalog_url() -> Option<String> {
    if cfg!(debug_assertions) {
        return std::env::var(TEST_ONLY_OLLAMA_CATALOG_URL_ENV)
            .ok()
            .filter(|url| !url.trim().is_empty());
    }
    Some(OLLAMA_CATALOG_URL.to_string())
}

/// The name a catalogue model runs under on the local Ollama: a plain name
/// takes `:cloud`, a tagged one `-cloud` on its tag. A bare catalogue name is
/// not found locally.
pub fn run_name(catalogue_name: &str) -> String {
    if catalogue_name.contains(':') {
        format!("{catalogue_name}-cloud")
    } else {
        format!("{catalogue_name}:cloud")
    }
}

/// Whether `id` is a cloud run name by its shape alone: a tag that is
/// `cloud` or ends in `-cloud`.
pub fn is_cloud_name(id: &str) -> bool {
    match id.split_once(':') {
        Some((_, tag)) => tag == "cloud" || tag.ends_with("-cloud"),
        None => false,
    }
}

/// One model a launch can run on. `id` is its run name, `label` what is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    pub id: String,
    pub label: String,
    pub cloud: bool,
}

/// What one discovery found. `catalogue_read` is false when the catalogue was
/// not asked, did not answer in time, or answered something unusable; the
/// list is then the local one alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub models: Vec<Offered>,
    pub catalogue_read: bool,
}

/// Every model this computer's Ollama lists, in its order, then every model
/// the catalogue at `catalog` lists that is not already there. A pulled cloud
/// model and its catalogue entry are one row: the local position, the
/// catalogue's label. The two are asked at once. A local Ollama that does not
/// answer is an `Err` whatever the catalogue said.
///
/// The catalogue read runs on its own thread and is waited for at most
/// `catalog_timeout`, then abandoned, because nothing else bounds a name
/// lookup.
pub fn discover_within(
    base: &str,
    catalog: Option<&str>,
    limits: Limits,
    catalog_timeout: Duration,
) -> Result<Discovered, OllamaError> {
    discover_with(&Net::system(), base, catalog, limits, catalog_timeout)
}

fn discover_with(
    net: &Net,
    base: &str,
    catalog: Option<&str>,
    limits: Limits,
    catalog_timeout: Duration,
) -> Result<Discovered, OllamaError> {
    let started = Instant::now();
    let asked = catalog.map(|url| {
        let (tx, rx) = mpsc::channel();
        let (net, url) = (net.clone(), url.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(catalogue(&net, &url, catalog_timeout));
        });
        rx
    });
    let local = listing(&request_with(
        net,
        base,
        "GET",
        "/api/tags",
        None,
        limits.timeout,
    )?)?;
    let names = asked.and_then(|answer| {
        match answer.recv_timeout(catalog_timeout.saturating_sub(started.elapsed())) {
            Ok(Ok(names)) => Some(names),
            Ok(Err(error)) => {
                tracing::warn!(?error, "the Ollama cloud catalogue could not be read");
                None
            }
            Err(_) => {
                tracing::warn!("the Ollama cloud catalogue did not answer in time");
                None
            }
        }
    });
    let catalogue_read = names.is_some();
    let mut models: Vec<Offered> = local
        .into_iter()
        .map(|m| Offered {
            id: m.name.clone(),
            label: m.name,
            cloud: m.cloud,
        })
        .collect();
    for name in names.unwrap_or_default() {
        let id = run_name(&name);
        match models.iter_mut().find(|row| row.id == id) {
            Some(row) => row.label = name,
            None => models.push(Offered {
                id,
                label: name,
                cloud: true,
            }),
        }
    }
    Ok(Discovered {
        models,
        catalogue_read,
    })
}

fn catalogue(net: &Net, url: &str, deadline: Duration) -> Result<Vec<String>, OllamaError> {
    let after_scheme = url
        .find("://")
        .map(|i| i + 3)
        .ok_or_else(|| OllamaError::BadAnswer(format!("not an address: {url}")))?;
    let (base, path) = match url[after_scheme..].find('/') {
        Some(i) => url.split_at(after_scheme + i),
        None => (url, "/"),
    };
    let body = request_with(net, base, "GET", path, None, deadline)?;
    Ok(listing(&body)?.into_iter().map(|m| m.name).collect())
}

/// One model Ollama lists. `cloud` is true when the listing carries a
/// `remote_host`, which both `:cloud` and `-cloud` names do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaModel {
    pub name: String,
    pub cloud: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OllamaError {
    /// Nothing answered, or the answer did not come in time.
    Unreachable,
    /// Something answered, and it was not a usable answer.
    BadAnswer(String),
}

/// The deadlines one reading runs under. [`LIMITS`] holds production's. A
/// test passes small ones, so an Ollama that never answers costs it
/// milliseconds, not [`OLLAMA_LOAD_TIMEOUT`].
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    pub load_timeout: Duration,
}

pub const LIMITS: Limits = Limits {
    timeout: OLLAMA_TIMEOUT,
    load_timeout: OLLAMA_LOAD_TIMEOUT,
};

/// A `/api/tags` answer, the local one or the catalogue's.
fn listing(body: &[u8]) -> Result<Vec<OllamaModel>, OllamaError> {
    let json = parse(body)?;
    let list = json
        .get("models")
        .and_then(|m| m.as_array())
        .ok_or_else(|| OllamaError::BadAnswer("no models list".into()))?;
    list.iter()
        .map(|entry| {
            let name = entry
                .get("name")
                .and_then(|n| n.as_str())
                .ok_or_else(|| OllamaError::BadAnswer("a model without a name".into()))?;
            Ok(OllamaModel {
                name: name.to_string(),
                cloud: entry.get("remote_host").is_some(),
            })
        })
        .collect()
}

/// The context window Ollama serves a model with, if it can be read. A cloud
/// model reports its own. A local one is read from the process listing when
/// it is loaded, then worked out from its settings (see
/// [`configured_window`]), and only when neither answers is it loaded and
/// read. Any failure or timeout is `None`.
pub fn served_window(
    base: &str,
    model: &str,
    cloud: bool,
    service_length: Option<u64>,
) -> Option<u64> {
    served_window_within(base, model, cloud, LIMITS, service_length)
}

/// A cloud model's window is the first `model_info` key ending in
/// `.context_length`. This workspace does not enable serde_json's
/// `preserve_order`, so keys iterate alphabetically and the alphabetically
/// first such key wins, not the first one Ollama wrote. Ollama reports one.
///
/// `service_length` is the Ollama service's `OLLAMA_CONTEXT_LENGTH`
/// ([`service_context_length`]). Loading is the last resort because a cold
/// load can outlast [`OLLAMA_LOAD_TIMEOUT`]: measured on 9 December 2026, a
/// 7.5B model on a 4 GB GPU did, and Ollama abandoned the load when the
/// request was dropped, so the first turn loaded it again.
///
/// Every request is HTTP/1.0: Ollama answers `/api/show` in chunked encoding
/// to an HTTP/1.1 request and plainly to an HTTP/1.0 one.
pub fn served_window_within(
    base: &str,
    model: &str,
    cloud: bool,
    limits: Limits,
    service_length: Option<u64>,
) -> Option<u64> {
    if cloud {
        let json = show(base, model, limits.timeout)?;
        return trained_window(&json);
    }
    if let Some(window) = loaded_window(base, model, limits.timeout) {
        return Some(window);
    }
    if let Some(window) = configured_window(base, model, service_length, limits.timeout) {
        return Some(window);
    }
    let load = serde_json::json!({ "model": model, "keep_alive": "10m" }).to_string();
    request(
        base,
        "POST",
        "/api/generate",
        Some(&load),
        limits.load_timeout,
    )
    .ok()?;
    loaded_window(base, model, limits.timeout)
}

fn show(base: &str, model: &str, timeout: Duration) -> Option<serde_json::Value> {
    let ask = serde_json::json!({ "model": model }).to_string();
    let body = request(base, "POST", "/api/show", Some(&ask), timeout).ok()?;
    parse(&body).ok()
}

/// The longest context the model was trained for.
fn trained_window(show: &serde_json::Value) -> Option<u64> {
    show.get("model_info")?
        .as_object()?
        .iter()
        .find(|(key, _)| key.ends_with(".context_length"))
        .and_then(|(_, value)| value.as_u64())
}

/// The window a local model will be served with, from its settings and
/// without loading it: the model's own `num_ctx` parameter when it has one,
/// otherwise the service's `OLLAMA_CONTEXT_LENGTH`, never more than the
/// model was trained for. Measured on 9 December 2026 against `/api/ps` once
/// loaded, for each case: a model's `num_ctx` of 8192, a service length of
/// 65536 under a trained 131072, and the same service length over a trained
/// 40960. Codex sends no `num_ctx` of its own, so no request overrides them.
///
/// `None` when neither setting is known: with no `OLLAMA_CONTEXT_LENGTH`
/// Ollama picks a default of its own, which was not measured.
fn configured_window(
    base: &str,
    model: &str,
    service_length: Option<u64>,
    timeout: Duration,
) -> Option<u64> {
    let json = show(base, model, timeout)?;
    let own = json
        .get("parameters")
        .and_then(|p| p.as_str())
        .and_then(num_ctx_parameter);
    let chosen = own.or(service_length)?;
    Some(trained_window(&json).map_or(chosen, |trained| chosen.min(trained)))
}

/// `num_ctx` from `/api/show`'s `parameters`, one `name value` per line.
fn num_ctx_parameter(parameters: &str) -> Option<u64> {
    parameters.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some("num_ctx"))
            .then(|| words.next()?.trim_matches('"').parse().ok())
            .flatten()
    })
}

/// The Ollama service's `OLLAMA_CONTEXT_LENGTH`, read from its systemd unit,
/// when `base` is this computer's Ollama at its standard address. A unit that
/// sets it through an `EnvironmentFile=` is not read, and neither is one with
/// another name: both leave the load as the way to learn the window.
pub fn service_context_length(base: &str) -> Option<u64> {
    if base != OLLAMA_URL {
        return None;
    }
    let argv = [
        "systemctl",
        "show",
        "ollama.service",
        "--property=Environment",
        "--value",
    ]
    .map(String::from);
    let ran =
        crate::launcher::run_bounded(&argv, std::time::Instant::now() + OLLAMA_TIMEOUT).ok()?;
    if !ran.ok() {
        return None;
    }
    context_length_in_environment(&ran.stdout)
}

/// `OLLAMA_CONTEXT_LENGTH` in a unit's `Environment` property, which systemd
/// prints as space-separated `NAME=value` words, quoting a word that holds
/// a space. A later assignment overrides an earlier one, as in systemd.
fn context_length_in_environment(environment: &str) -> Option<u64> {
    environment
        .split_whitespace()
        .filter_map(|word| {
            word.trim_matches('"')
                .strip_prefix("OLLAMA_CONTEXT_LENGTH=")
        })
        .next_back()
        .and_then(|value| value.parse().ok())
        .filter(|&length: &u64| length > 0)
}

fn loaded_window(base: &str, model: &str, timeout: Duration) -> Option<u64> {
    let body = request(base, "GET", "/api/ps", None, timeout).ok()?;
    let json = parse(&body).ok()?;
    json.get("models")?.as_array()?.iter().find_map(|entry| {
        let named = ["name", "model"]
            .iter()
            .any(|key| entry.get(key).and_then(|v| v.as_str()) == Some(model));
        named.then(|| entry.get("context_length").and_then(|v| v.as_u64()))?
    })
}

fn parse(body: &[u8]) -> Result<serde_json::Value, OllamaError> {
    serde_json::from_slice(body).map_err(|e| OllamaError::BadAnswer(format!("not JSON: {e}")))
}

/// How a request reaches its server: the name lookup, and the authorities a
/// TLS certificate must chain to. Production uses [`Net::system`]. A test
/// injects a lookup that never returns, or its own authority.
#[derive(Clone)]
struct Net {
    resolve: Arc<Resolve>,
    /// Trusted in place of the system's bundle when present.
    trust: Option<X509>,
}

type Resolve = dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync;

impl Net {
    fn system() -> Net {
        Net {
            resolve: Arc::new(|host, port| (host, port).to_socket_addrs().map(Iterator::collect)),
            trust: None,
        }
    }
}

fn system_ca_file() -> Option<PathBuf> {
    if let Some(file) = std::env::var_os("SSL_CERT_FILE").filter(|f| !f.is_empty()) {
        return Some(file.into());
    }
    CA_BUNDLES.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// A client that checks the server's certificate against `trust`, or the
/// system's bundle, and its host name.
fn tls_client(trust: Option<&X509>) -> Result<SslConnector, OllamaError> {
    let setup = |e: openssl::error::ErrorStack| OllamaError::BadAnswer(format!("TLS setup: {e}"));
    let mut builder = SslConnector::builder(SslMethod::tls_client()).map_err(setup)?;
    match trust {
        Some(cert) => builder
            .cert_store_mut()
            .add_cert(cert.clone())
            .map_err(setup)?,
        None => {
            let file = system_ca_file()
                .ok_or_else(|| OllamaError::BadAnswer("no certificate authorities found".into()))?;
            builder.set_ca_file(&file).map_err(setup)?;
        }
    }
    Ok(builder.build())
}

enum Conn {
    Plain(TcpStream),
    Tls(Box<SslStream<TcpStream>>),
}

impl Conn {
    fn tcp(&self) -> &TcpStream {
        match self {
            Conn::Plain(tcp) => tcp,
            Conn::Tls(tls) => tls.get_ref(),
        }
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(tcp) => tcp.read(buf),
            Conn::Tls(tls) => tls.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Conn::Plain(tcp) => tcp.write(buf),
            Conn::Tls(tls) => tls.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Conn::Plain(tcp) => tcp.flush(),
            Conn::Tls(tls) => tls.flush(),
        }
    }
}

fn host_and_port(authority: &str, default: u16) -> Result<(&str, u16), OllamaError> {
    let bad = || OllamaError::BadAnswer(format!("not an address: {authority}"));
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or_else(bad)?;
        (host, after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        Some(port) => port.parse().map_err(|_| bad())?,
        None => default,
    };
    Ok((host, port))
}

/// One request, one answer, all inside `deadline`. Returns the body of a 200.
fn request(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    deadline: Duration,
) -> Result<Vec<u8>, OllamaError> {
    request_with(&Net::system(), base, method, path, body, deadline)
}

/// A connection to the first of `addrs` that accepts one, tried in the
/// order the lookup gave them. Each address gets an equal share of what is
/// left of the deadline when its turn comes, so one that never answers
/// cannot spend the time the others need, and the whole stays inside it.
fn connect_any(
    addrs: &[SocketAddr],
    remaining: impl Fn() -> Duration,
) -> Result<TcpStream, OllamaError> {
    for (i, addr) in addrs.iter().enumerate() {
        let left = remaining();
        if left.is_zero() {
            break;
        }
        let share = left / u32::try_from(addrs.len() - i).unwrap_or(u32::MAX);
        if let Ok(tcp) = TcpStream::connect_timeout(addr, share.max(Duration::from_millis(1))) {
            return Ok(tcp);
        }
    }
    Err(OllamaError::Unreachable)
}

fn open(
    net: &Net,
    base: &str,
    remaining: &dyn Fn() -> Duration,
) -> Result<(Conn, String), OllamaError> {
    let (tls, authority) = if let Some(rest) = base.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = base.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(OllamaError::BadAnswer(format!(
            "not an http or https address: {base}"
        )));
    };
    let authority = authority.trim_end_matches('/');
    let (host, port) = host_and_port(authority, if tls { 443 } else { 80 })?;
    let addrs = (net.resolve)(host, port).map_err(|_| OllamaError::Unreachable)?;
    let tcp = connect_any(&addrs, remaining)?;
    let stream = if tls {
        let left = remaining().max(Duration::from_millis(1));
        tcp.set_read_timeout(Some(left))
            .and_then(|()| tcp.set_write_timeout(Some(left)))
            .map_err(|_| OllamaError::Unreachable)?;
        match tls_client(net.trust.as_ref())?.connect(host, tcp) {
            Ok(tls) => Conn::Tls(Box::new(tls)),
            Err(HandshakeError::Failure(mid)) => {
                return Err(OllamaError::BadAnswer(format!("TLS: {}", mid.error())))
            }
            Err(HandshakeError::SetupFailure(e)) => {
                return Err(OllamaError::BadAnswer(format!("TLS setup: {e}")))
            }
            Err(HandshakeError::WouldBlock(_)) => return Err(OllamaError::Unreachable),
        }
    } else {
        Conn::Plain(tcp)
    };
    Ok((stream, authority.to_string()))
}

fn read_capped(
    stream: &mut Conn,
    remaining: &dyn Fn() -> Duration,
) -> Result<Vec<u8>, OllamaError> {
    let cap = OLLAMA_MAX_BODY + HEAD_SLACK;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let left = remaining();
        if left.is_zero() {
            return Err(OllamaError::Unreachable);
        }
        stream
            .tcp()
            .set_read_timeout(Some(left))
            .map_err(|_| OllamaError::Unreachable)?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > cap {
                    return Err(OllamaError::BadAnswer("the answer is too large".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(OllamaError::Unreachable),
        }
    }
    Ok(raw)
}

fn decode_response(raw: &[u8]) -> Result<Vec<u8>, OllamaError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| OllamaError::BadAnswer("no response head".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| OllamaError::BadAnswer("no status line".into()))?;
    if head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    }) {
        return Err(OllamaError::BadAnswer("a chunked answer".into()));
    }
    if status != 200 {
        return Err(OllamaError::BadAnswer(format!("status {status}")));
    }
    let body = raw[split + 4..].to_vec();
    if body.len() > OLLAMA_MAX_BODY {
        return Err(OllamaError::BadAnswer("the answer is too large".into()));
    }
    Ok(body)
}

/// [`request`] through `net`, to an `http://` or `https://` base. The socket's
/// timeouts are set to what is left of `deadline` before the TLS handshake and
/// before each read. The name lookup has no deadline of its own, so a caller
/// that needs one runs this on a thread it can abandon.
fn request_with(
    net: &Net,
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    deadline: Duration,
) -> Result<Vec<u8>, OllamaError> {
    let started = Instant::now();
    let remaining = || deadline.saturating_sub(started.elapsed());
    let (mut stream, authority) = open(net, base, &remaining)?;
    let payload = body.unwrap_or("");
    let mut head = format!("{method} {path} HTTP/1.0\r\nHost: {authority}\r\nConnection: close\r\nAccept: application/json\r\n");
    if body.is_some() {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    head.push_str("\r\n");
    head.push_str(payload);
    let _ = stream
        .tcp()
        .set_write_timeout(Some(remaining().max(Duration::from_millis(1))));
    stream
        .write_all(head.as_bytes())
        .map_err(|_| OllamaError::Unreachable)?;

    let raw = read_capped(&mut stream, &remaining)?;
    decode_response(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};

    type Handler = dyn Fn(&str, &str, &str) -> (u16, String) + Send + Sync;

    /// A fake Ollama that answers through the handler and records each
    /// request as "METHOD path".
    struct Fake {
        base: String,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        fn start(
            handler: impl Fn(&str, &str, &str) -> (u16, String) + Send + Sync + 'static,
        ) -> Fake {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let handler: Arc<Handler> = Arc::new(handler);
            let log = seen.clone();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(conn) = conn else { return };
                    let (handler, log) = (handler.clone(), log.clone());
                    std::thread::spawn(move || serve(conn, &*handler, &log));
                }
            });
            Fake { base, seen }
        }

        fn seen(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|l| !l.starts_with("version "))
                .cloned()
                .collect()
        }

        fn versions(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter_map(|l| l.strip_prefix("version ").map(str::to_string))
                .collect()
        }
    }

    fn serve(mut conn: TcpStream, handler: &Handler, log: &Mutex<Vec<String>>) {
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            if conn.read(&mut byte).unwrap_or(0) == 0 {
                return;
            }
            raw.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&raw).to_string();
        let mut first = head.lines().next().unwrap().split_whitespace();
        let (method, path) = (first.next().unwrap(), first.next().unwrap());
        let version = first.next().unwrap().to_string();
        log.lock().unwrap().push(format!("version {version}"));
        let length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        conn.read_exact(&mut body).unwrap();
        log.lock().unwrap().push(format!("{method} {path}"));
        let (status, answer) = handler(method, path, &String::from_utf8_lossy(&body));
        let _ = write!(
            conn,
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        );
    }

    fn small() -> Limits {
        Limits {
            timeout: Duration::from_millis(500),
            load_timeout: Duration::from_millis(150),
        }
    }

    /// Every model the Ollama at `base` lists, read as discovery reads its
    /// local listing.
    fn models(base: &str) -> Result<Vec<OllamaModel>, OllamaError> {
        listing(&request(base, "GET", "/api/tags", None, LIMITS.timeout)?)
    }

    const TAGS: &str = include_str!("../tests/fixtures/ollama/api-tags.json");

    #[test]
    fn models_parses_the_real_listing_and_marks_cloud_ones() {
        let fake = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let got = models(&fake.base).unwrap();
        let pairs: Vec<(&str, bool)> = got.iter().map(|m| (m.name.as_str(), m.cloud)).collect();
        assert_eq!(
            pairs,
            vec![
                ("gemma4:31b-cloud", true),
                ("qwen3:0.6b", false),
                ("nemotron-3-ultra:cloud", true)
            ]
        );
        assert_eq!(fake.seen(), vec!["GET /api/tags"]);
    }

    #[test]
    fn nothing_listening_is_unreachable() {
        let refused = refused();
        assert_eq!(models(&refused.url()), Err(OllamaError::Unreachable));
    }

    #[test]
    fn a_body_over_the_cap_is_a_bad_answer() {
        let fake = Fake::start(|_, _, _| (200, "x".repeat(OLLAMA_MAX_BODY + 1)));
        assert!(matches!(models(&fake.base), Err(OllamaError::BadAnswer(_))));
    }

    #[test]
    fn a_cloud_window_is_the_context_length_in_model_info() {
        let fake = Fake::start(|_, _, body| {
            assert!(body.contains("\"model\":\"nemotron-3-ultra:cloud\""));
            (200, r#"{"model_info":{"general.architecture":"nemotron","nemotron.context_length":262144}}"#.into())
        });
        assert_eq!(
            served_window_within(&fake.base, "nemotron-3-ultra:cloud", true, small(), None),
            Some(262144)
        );
        assert_eq!(fake.seen(), vec!["POST /api/show"]);
    }

    #[test]
    fn a_local_model_not_loaded_is_loaded_then_read() {
        let loaded = Arc::new(Mutex::new(false));
        let flag = loaded.clone();
        let fake = Fake::start(move |_, path, body| match path {
            "/api/generate" => {
                assert!(body.contains("\"keep_alive\":\"10m\""));
                assert!(!body.contains("prompt"));
                *flag.lock().unwrap() = true;
                (200, r#"{"done":true}"#.into())
            }
            "/api/ps" if *flag.lock().unwrap() => (
                200,
                r#"{"models":[{"name":"qwen3:0.6b","model":"qwen3:0.6b","context_length":4096}]}"#
                    .into(),
            ),
            "/api/ps" => (200, r#"{"models":[]}"#.into()),
            _ => (404, String::new()),
        });
        assert_eq!(
            served_window_within(&fake.base, "qwen3:0.6b", false, small(), None),
            Some(4096)
        );
        assert_eq!(
            fake.seen(),
            vec![
                "GET /api/ps",
                "POST /api/show",
                "POST /api/generate",
                "GET /api/ps"
            ]
        );
    }

    /// A fake whose process listing is empty and whose `/api/show` answers
    /// `show`. Any load fails the test.
    fn unloaded(show: &'static str) -> Fake {
        Fake::start(move |_, path, _| match path {
            "/api/ps" => (200, r#"{"models":[]}"#.into()),
            "/api/show" => (200, show.into()),
            other => panic!("unexpected {other}"),
        })
    }

    #[test]
    fn a_local_window_is_the_service_length_without_loading_the_model() {
        let fake = unloaded(
            r#"{"parameters":"temperature 1\ntop_k 64","model_info":{"gemma4.context_length":131072}}"#,
        );
        assert_eq!(
            served_window_within(&fake.base, "gemma4:e4b", false, small(), Some(65536)),
            Some(65536)
        );
        assert_eq!(fake.seen(), vec!["GET /api/ps", "POST /api/show"]);
    }

    #[test]
    fn a_service_length_over_the_trained_window_is_capped() {
        let fake = unloaded(r#"{"parameters":"","model_info":{"qwen3.context_length":40960}}"#);
        assert_eq!(
            served_window_within(&fake.base, "qwen3:0.6b", false, small(), Some(65536)),
            Some(40960)
        );
    }

    #[test]
    fn a_models_own_num_ctx_outranks_the_service_length() {
        let fake = unloaded(
            r#"{"parameters":"stop \"<|im_end|>\"\nnum_ctx                        8192\ntop_p 0.95","model_info":{"qwen3.context_length":40960}}"#,
        );
        assert_eq!(
            served_window_within(&fake.base, "probe", false, small(), Some(65536)),
            Some(8192)
        );
        assert_eq!(
            served_window_within(&fake.base, "probe", false, small(), None),
            Some(8192)
        );
    }

    #[test]
    fn with_no_setting_known_the_model_is_loaded_and_read() {
        let loaded = Arc::new(Mutex::new(false));
        let flag = loaded.clone();
        let fake = Fake::start(move |_, path, _| match path {
            "/api/show" => (
                200,
                r#"{"parameters":"top_k 20","model_info":{"qwen3.context_length":40960}}"#.into(),
            ),
            "/api/generate" => {
                *flag.lock().unwrap() = true;
                (200, r#"{"done":true}"#.into())
            }
            "/api/ps" if *flag.lock().unwrap() => (
                200,
                r#"{"models":[{"name":"qwen3:0.6b","context_length":4096}]}"#.into(),
            ),
            "/api/ps" => (200, r#"{"models":[]}"#.into()),
            _ => (404, String::new()),
        });
        assert_eq!(
            served_window_within(&fake.base, "qwen3:0.6b", false, small(), None),
            Some(4096)
        );
    }

    #[test]
    fn the_service_length_is_read_from_the_units_environment() {
        let read = context_length_in_environment;
        assert_eq!(
            read("PATH=/usr/local/sbin:/usr/bin OLLAMA_CONTEXT_LENGTH=65536"),
            Some(65536)
        );
        assert_eq!(
            read(r#""HOME=/a b" OLLAMA_CONTEXT_LENGTH=4096 OLLAMA_CONTEXT_LENGTH=32768"#),
            Some(32768)
        );
        assert_eq!(read(r#""OLLAMA_CONTEXT_LENGTH=8192""#), Some(8192));
        assert_eq!(read("PATH=/usr/bin OLLAMA_HOST=0.0.0.0"), None);
        assert_eq!(read("OLLAMA_CONTEXT_LENGTH=0"), None);
        assert_eq!(read("OLLAMA_CONTEXT_LENGTH=big"), None);
        assert_eq!(read(""), None);
    }

    #[test]
    fn another_ollama_than_this_computers_has_no_service_length() {
        assert_eq!(service_context_length("http://127.0.0.1:9"), None);
        assert_eq!(service_context_length("http://example.invalid:11434"), None);
    }

    #[test]
    fn a_local_model_already_loaded_is_not_loaded_again() {
        let fake = Fake::start(|_, _, _| {
            (
                200,
                r#"{"models":[{"name":"qwen3:0.6b","model":"qwen3:0.6b","context_length":8192}]}"#
                    .into(),
            )
        });
        assert_eq!(
            served_window_within(&fake.base, "qwen3:0.6b", false, small(), None),
            Some(8192)
        );
        assert_eq!(fake.seen(), vec!["GET /api/ps"]);
    }

    #[test]
    fn a_load_that_outlasts_its_timeout_is_none() {
        let (release, held): (Sender<()>, Receiver<()>) = channel();
        let held = Mutex::new(held);
        let started = Arc::new(Mutex::new(false));
        let flag = started.clone();
        // Once the load has begun, a process listing names the model, so a
        // reader that continued after the timeout would find a window.
        let fake = Fake::start(move |_, path, _| {
            if path == "/api/generate" {
                *flag.lock().unwrap() = true;
                let _ = held.lock().unwrap().recv();
            }
            if *flag.lock().unwrap() {
                return (
                    200,
                    r#"{"models":[{"name":"qwen3:0.6b","context_length":4096}]}"#.into(),
                );
            }
            (200, r#"{"models":[]}"#.into())
        });
        assert_eq!(
            served_window_within(&fake.base, "qwen3:0.6b", false, small(), None),
            None
        );
        drop(release);
    }

    #[test]
    fn every_request_line_is_http_1_0() {
        let fake = Fake::start(|_, _, _| (200, TAGS.to_string()));
        models(&fake.base).unwrap();
        assert_eq!(fake.versions(), vec!["HTTP/1.0"]);
    }

    #[test]
    fn a_chunked_answer_is_a_bad_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = conn.read(&mut buf);
            let _ = conn.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n",
            );
        });
        assert!(matches!(
            models(&base),
            Err(OllamaError::BadAnswer(ref why)) if why == "a chunked answer"
        ));
    }

    #[test]
    fn a_500_from_show_is_none() {
        let fake = Fake::start(|_, _, _| (500, r#"{"model_info":{"x.context_length":8}}"#.into()));
        assert_eq!(
            served_window_within(&fake.base, "m:cloud", true, small(), None),
            None
        );
    }

    const CATALOG: &str = include_str!("../tests/fixtures/ollama/catalog-tags.json");

    fn row(id: &str, label: &str, cloud: bool) -> Offered {
        Offered {
            id: id.into(),
            label: label.into(),
            cloud,
        }
    }

    /// The three rows `api-tags.json` lists, as discovery offers them.
    fn local_rows() -> Vec<Offered> {
        vec![
            row("gemma4:31b-cloud", "gemma4:31b-cloud", true),
            row("qwen3:0.6b", "qwen3:0.6b", false),
            row("nemotron-3-ultra:cloud", "nemotron-3-ultra:cloud", true),
        ]
    }

    /// An address that refuses connections for as long as the guard lives.
    /// Binding and dropping a listener would free the port for another
    /// parallel test's fake server to take; see `proto::testing::RefusedAddr`.
    fn refused() -> proto::testing::RefusedAddr {
        proto::testing::RefusedAddr::new()
    }

    /// A certificate authority, and a leaf it signed for `host` with its key.
    fn authority_and_leaf(
        host: &str,
    ) -> (
        openssl::x509::X509,
        openssl::x509::X509,
        openssl::pkey::PKey<openssl::pkey::Private>,
    ) {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::ec::{EcGroup, EcKey};
        use openssl::hash::MessageDigest;
        use openssl::nid::Nid;
        use openssl::pkey::PKey;
        use openssl::x509::extension::{
            BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAlternativeName,
        };
        use openssl::x509::{X509Builder, X509NameBuilder};

        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
        let key = || PKey::from_ec_key(EcKey::generate(&group).unwrap()).unwrap();
        let name = |cn: &str| {
            let mut name = X509NameBuilder::new().unwrap();
            name.append_entry_by_text("CN", cn).unwrap();
            name.build()
        };
        let start = |serial: u32| {
            let mut b = X509Builder::new().unwrap();
            b.set_version(2).unwrap();
            b.set_serial_number(&BigNum::from_u32(serial).unwrap().to_asn1_integer().unwrap())
                .unwrap();
            b.set_not_before(&Asn1Time::days_from_now(0).unwrap())
                .unwrap();
            b.set_not_after(&Asn1Time::days_from_now(1).unwrap())
                .unwrap();
            b
        };

        let ca_key = key();
        let ca_name = name("tunel test authority");
        let mut b = start(1);
        b.set_subject_name(&ca_name).unwrap();
        b.set_issuer_name(&ca_name).unwrap();
        b.set_pubkey(&ca_key).unwrap();
        b.append_extension(BasicConstraints::new().critical().ca().build().unwrap())
            .unwrap();
        b.append_extension(
            KeyUsage::new()
                .critical()
                .key_cert_sign()
                .crl_sign()
                .build()
                .unwrap(),
        )
        .unwrap();
        b.sign(&ca_key, MessageDigest::sha256()).unwrap();
        let ca = b.build();

        let leaf_key = key();
        let mut b = start(2);
        b.set_subject_name(&name(host)).unwrap();
        b.set_issuer_name(&ca_name).unwrap();
        b.set_pubkey(&leaf_key).unwrap();
        let san = SubjectAlternativeName::new()
            .dns(host)
            .build(&b.x509v3_context(Some(&ca), None))
            .unwrap();
        b.append_extension(san).unwrap();
        b.append_extension(
            KeyUsage::new()
                .critical()
                .digital_signature()
                .build()
                .unwrap(),
        )
        .unwrap();
        b.append_extension(ExtendedKeyUsage::new().server_auth().build().unwrap())
            .unwrap();
        b.sign(&ca_key, MessageDigest::sha256()).unwrap();
        (ca, b.build(), leaf_key)
    }

    fn loopback_net(port: u16, trust: openssl::x509::X509) -> Net {
        let system = Net::system();
        Net {
            resolve: Arc::new(move |host, other| {
                if host.ends_with(".test") {
                    return Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]);
                }
                (system.resolve)(host, other)
            }),
            trust: Some(trust),
        }
    }

    #[test]
    fn a_plain_catalogue_name_runs_as_colon_cloud_and_a_tagged_one_as_dash_cloud() {
        assert_eq!(run_name("glm-5.3"), "glm-5.3:cloud");
        assert_eq!(run_name("clef:27b"), "clef:27b-cloud");
        for cloud in ["glm-5.3:cloud", "clef:27b-cloud", "gemma4:31b-cloud"] {
            assert!(is_cloud_name(cloud), "{cloud}");
        }
        for local in ["qwen3:0.6b", "glm-5.3", "my-cloud", "gemma4:e4b"] {
            assert!(!is_cloud_name(local), "{local}");
        }
    }

    #[test]
    fn discovery_lists_local_first_then_the_catalogue_and_a_pulled_cloud_model_is_one_row() {
        let local = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let catalogue = Fake::start(|_, _, _| (200, CATALOG.to_string()));
        let url = format!("{}/catalog/api/tags", catalogue.base);
        let got =
            discover_within(&local.base, Some(&url), small(), OLLAMA_CATALOG_TIMEOUT).unwrap();
        assert_eq!(
            got,
            Discovered {
                models: vec![
                    row("gemma4:31b-cloud", "gemma4:31b-cloud", true),
                    row("qwen3:0.6b", "qwen3:0.6b", false),
                    row("nemotron-3-ultra:cloud", "nemotron-3-ultra", true),
                    row("glm-5.3:cloud", "glm-5.3", true),
                    row("clef:27b-cloud", "clef:27b", true),
                ],
                catalogue_read: true,
            }
        );
        assert_eq!(catalogue.seen(), vec!["GET /catalog/api/tags"]);
        assert_eq!(catalogue.versions(), vec!["HTTP/1.0"]);
    }

    #[test]
    fn discovery_asks_both_at_once() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // Each fake answers only once the other has been asked, so a reading
        // that waits for one before asking the other gets a 500.
        let local_asked = Arc::new(AtomicBool::new(false));
        let catalogue_asked = Arc::new(AtomicBool::new(false));
        let answer_after = |mine: Arc<AtomicBool>, other: Arc<AtomicBool>, body: &'static str| {
            move |_: &str, _: &str, _: &str| {
                mine.store(true, Ordering::SeqCst);
                match proto::testing::try_wait("the other side to be asked", || {
                    Ok(other.load(Ordering::SeqCst).then_some(()))
                }) {
                    Ok(()) => (200, body.to_string()),
                    Err(_) => (500, String::new()),
                }
            }
        };
        let local = Fake::start(answer_after(
            local_asked.clone(),
            catalogue_asked.clone(),
            TAGS,
        ));
        let catalogue = Fake::start(answer_after(catalogue_asked, local_asked, CATALOG));
        let url = format!("{}/api/tags", catalogue.base);
        let got = discover_within(&local.base, Some(&url), LIMITS, OLLAMA_CATALOG_TIMEOUT).unwrap();
        assert!(got.catalogue_read);
        assert_eq!(got.models.len(), 5);
    }

    #[test]
    fn a_catalogue_that_does_not_answer_leaves_the_local_list_and_says_so() {
        let local = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let refused = refused();
        let url = format!("{}/api/tags", refused.url());
        let got =
            discover_within(&local.base, Some(&url), small(), OLLAMA_CATALOG_TIMEOUT).unwrap();
        assert_eq!(
            got,
            Discovered {
                models: local_rows(),
                catalogue_read: false,
            }
        );
    }

    #[test]
    fn a_local_ollama_that_does_not_answer_is_unreachable_whatever_the_catalogue_says() {
        let catalogue = Fake::start(|_, _, _| (200, CATALOG.to_string()));
        let url = format!("{}/api/tags", catalogue.base);
        assert_eq!(
            discover_within(
                &refused().url(),
                Some(&url),
                small(),
                OLLAMA_CATALOG_TIMEOUT
            ),
            Err(OllamaError::Unreachable)
        );
    }

    #[test]
    fn a_catalogue_stalled_in_its_handshake_is_abandoned_at_its_deadline() {
        let local = Fake::start(|_, _, _| (200, TAGS.to_string()));
        // Accepts, reads the client's hello, and never answers it.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (hello, heard) = channel();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { return };
                let mut first = [0u8; 1];
                if conn.read_exact(&mut first).is_ok() {
                    let _ = hello.send(first[0]);
                }
                held.push(conn);
            }
        });
        let (ca, _, _) = authority_and_leaf("catalogue.test");
        let net = loopback_net(port, ca);
        let deadline = Duration::from_millis(200);
        let started = Instant::now();
        let got = discover_with(
            &net,
            &local.base,
            Some("https://catalogue.test/api/tags"),
            small(),
            deadline,
        )
        .unwrap();
        let took = started.elapsed();
        assert_eq!(
            got,
            Discovered {
                models: local_rows(),
                catalogue_read: false,
            }
        );
        assert!(
            took < deadline + proto::testing::WAIT,
            "took {took:?} against a {deadline:?} deadline"
        );
        // 0x16 opens a TLS handshake record: the stall was in the handshake.
        let first = proto::testing::wait("the client's first byte", || match heard.try_recv() {
            Ok(byte) => Ok(Some(byte)),
            Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
            Err(e) => Err(e.to_string()),
        });
        assert_eq!(first, 0x16);
    }

    #[test]
    fn a_catalogue_whose_name_never_resolves_is_abandoned_at_its_deadline() {
        let local = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let (_never, blocked) = channel::<()>();
        let blocked = Arc::new(Mutex::new(blocked));
        let system = Net::system();
        let net = Net {
            resolve: Arc::new(move |host, port| {
                if host == "never.test" {
                    let _ = blocked.lock().unwrap().recv();
                }
                (system.resolve)(host, port)
            }),
            trust: None,
        };
        let deadline = Duration::from_millis(200);
        let started = Instant::now();
        let got = discover_with(
            &net,
            &local.base,
            Some("https://never.test/api/tags"),
            small(),
            deadline,
        )
        .unwrap();
        let took = started.elapsed();
        assert!(!got.catalogue_read);
        assert_eq!(got.models, local_rows());
        assert!(
            took < deadline + proto::testing::WAIT,
            "took {took:?} against a {deadline:?} deadline"
        );
    }

    /// A loopback address whose accept queue is full, so a connect to it
    /// is never answered: the listener's backlog is one, one connection fills
    /// it, and the kernel drops every later SYN. The returned listener and
    /// stream keep it that way while they are held.
    fn blackhole() -> (SocketAddr, (TcpListener, TcpStream)) {
        use std::os::fd::FromRawFd;
        // SAFETY: a fresh socket, bound and put to listen; its descriptor is
        // owned by the listener built from it and nothing else.
        let listener = unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            assert!(fd >= 0);
            let addr = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: 0,
                sin_addr: libc::in_addr {
                    s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
                },
                sin_zero: [0; 8],
            };
            assert_eq!(
                libc::bind(
                    fd,
                    std::ptr::addr_of!(addr).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                ),
                0
            );
            assert_eq!(libc::listen(fd, 0), 0);
            TcpListener::from_raw_fd(fd)
        };
        let addr = listener.local_addr().unwrap();
        let filler = TcpStream::connect(addr).unwrap();
        (addr, (listener, filler))
    }

    fn addresses_net(addrs: Vec<SocketAddr>) -> Net {
        Net {
            resolve: Arc::new(move |_, _| Ok(addrs.clone())),
            trust: None,
        }
    }

    #[test]
    fn every_resolved_address_is_tried_when_the_first_refuses() {
        let fake = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let good: SocketAddr = fake.base.trim_start_matches("http://").parse().unwrap();
        let refused = refused();
        let bad: SocketAddr = refused.addr();
        let net = addresses_net(vec![bad, good]);
        let body = request_with(
            &net,
            "http://catalogue.test",
            "GET",
            "/api/tags",
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(listing(&body).unwrap().len(), 3);
    }

    #[test]
    fn a_first_address_that_never_answers_leaves_time_for_the_next() {
        let fake = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let good: SocketAddr = fake.base.trim_start_matches("http://").parse().unwrap();
        let (hole, _held) = blackhole();
        let net = addresses_net(vec![hole, good]);
        let deadline = Duration::from_secs(2);
        let started = Instant::now();
        let body = request_with(
            &net,
            "http://catalogue.test",
            "GET",
            "/api/tags",
            None,
            deadline,
        )
        .unwrap();
        assert_eq!(listing(&body).unwrap().len(), 3);
        assert!(started.elapsed() < deadline, "took {:?}", started.elapsed());
    }

    #[test]
    fn a_catalogue_served_over_tls_is_read_and_a_certificate_for_another_host_is_refused() {
        use openssl::ssl::{SslAcceptor, SslMethod};
        let (ca, leaf, key) = authority_and_leaf("catalogue.test");
        let mut acceptor = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        acceptor.set_private_key(&key).unwrap();
        acceptor.set_certificate(&leaf).unwrap();
        let acceptor = acceptor.build();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (lines, asked) = channel();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { return };
                let Ok(mut tls) = acceptor.accept(conn) else {
                    continue;
                };
                let mut raw = Vec::new();
                let mut byte = [0u8; 1];
                while !raw.ends_with(b"\r\n\r\n") {
                    if tls.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    raw.push(byte[0]);
                }
                let _ = lines.send(
                    String::from_utf8_lossy(&raw)
                        .lines()
                        .next()
                        .map(str::to_string),
                );
                // HTTP/1.0 delimited by the close, and closed without a TLS
                // close-notify, as a server may.
                let _ = write!(
                    tls,
                    "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{CATALOG}"
                );
                let _ = tls.flush();
                drop(tls);
            }
        });
        let local = Fake::start(|_, _, _| (200, TAGS.to_string()));
        let net = loopback_net(port, ca);

        let got = discover_with(
            &net,
            &local.base,
            Some(&format!("https://catalogue.test:{port}/api/tags")),
            small(),
            OLLAMA_CATALOG_TIMEOUT,
        )
        .unwrap();
        assert!(got.catalogue_read);
        assert_eq!(got.models.len(), 5);
        assert_eq!(
            asked.try_recv(),
            Ok(Some("GET /api/tags HTTP/1.0".to_string()))
        );

        let other = request_with(
            &net,
            &format!("https://another.test:{port}"),
            "GET",
            "/api/tags",
            None,
            OLLAMA_CATALOG_TIMEOUT,
        );
        match other {
            Err(OllamaError::BadAnswer(why)) => {
                assert!(why.contains("certificate verify failed"), "{why}")
            }
            other => panic!("a certificate for another host was taken: {other:?}"),
        }
    }

    #[test]
    fn a_debug_build_reads_no_catalogue_unless_its_override_names_one() {
        std::env::remove_var(TEST_ONLY_OLLAMA_CATALOG_URL_ENV);
        assert_eq!(catalog_url(), None);
        std::env::set_var(TEST_ONLY_OLLAMA_CATALOG_URL_ENV, "  ");
        assert_eq!(catalog_url(), None);
        std::env::set_var(
            TEST_ONLY_OLLAMA_CATALOG_URL_ENV,
            "http://127.0.0.1:1/api/tags",
        );
        let named = catalog_url();
        std::env::remove_var(TEST_ONLY_OLLAMA_CATALOG_URL_ENV);
        assert_eq!(named, Some("http://127.0.0.1:1/api/tags".to_string()));
    }

    #[test]
    fn the_address_override_is_read_in_a_debug_build() {
        std::env::set_var(TEST_ONLY_OLLAMA_URL_ENV, "http://127.0.0.1:1");
        let got = base_url();
        std::env::remove_var(TEST_ONLY_OLLAMA_URL_ENV);
        assert_eq!(got, "http://127.0.0.1:1");
    }
}

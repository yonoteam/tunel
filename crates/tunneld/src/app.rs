use crate::config::Config;
use crate::hub::Hub;
use axum::response::IntoResponse;
use proto::identity::Keys;
use proto::link::TunToCp;
use proto::update::TunToUpdater;
use proto::wire::ServerMsg;
use std::collections::HashMap;
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

pub struct App {
    pub hub: Mutex<Hub>,
    pub keys: Keys,
    pub registry_path: PathBuf,
    pub cp_tx: mpsc::Sender<TunToCp>,
    /// Forward updater commands over `card.sock`, as `cp_tx` forwards to the
    /// control plane. The receiver always exists: either `cardlink::run` redials
    /// the configured updater, or the fallback drains commands and refuses deploy
    /// responses. An absent updater therefore cannot leave `Effect::ToUpdater`
    /// waiting for a receiver to be created.
    pub updater_tx: mpsc::Sender<TunToUpdater>,
    pub deploy_decisions: crate::deploy_decline::DeployDecisions,
    pub direct: Mutex<HashMap<String, mpsc::Sender<ServerMsg>>>,
    /// Route dictation results to the initiating browser connection. Device-only
    /// routing could deliver a final to a newer Safari tab instead of the installed
    /// app that began dictation.
    pub dictation_direct: Mutex<HashMap<(String, String), mpsc::Sender<ServerMsg>>>,
    /// Correlate control-plane answers with requesting connections. Like
    /// dictation, reads, previews and other queries must not be answered through
    /// [`App::direct`] when a newer connection would discard the unsolicited reply.
    /// Uncorrelated answers retain device-level routing.
    pub answers: crate::answers::AnswerRoutes,
    pub wg: crate::config::WgParams,
    pub vapid_pem: Vec<u8>,
    /// Serialize connection handlers' registry load-modify-save sequences so
    /// concurrent pairings or push updates cannot overwrite each other's changes.
    ///
    /// Reload the registry inside each guarded section. A separate `tunneld
    /// issue-token` process writes the file while the daemon runs, so caching a
    /// registry here would miss its tokens. This mutex serializes only this
    /// daemon's connections, not other processes.
    pub registry_lock: Mutex<()>,
    /// The time budget bounds unauthenticated Noise handshakes from Hello
    /// through session setup. A stalled client must not retain tasks and
    /// descriptors indefinitely and starve watch or kill traffic. The `serve`
    /// function reads the budget from `TUNNELD_HANDSHAKE_TIMEOUT_MS`,
    /// defaulting to 10s.
    pub handshake_timeout: std::time::Duration,
    pub refusals: RecentRefusals,
    /// The counter records both messages rejected for the `update` channel,
    /// including mismatched embedded frames, and connections rejected by the cp
    /// peer check. Count connection rejection as well as malformed messages so
    /// socket probes are recorded.
    ///
    /// Only tests and logs expose this counter. A cp-link refusal has neither a
    /// device id nor a device command suitable for `TunToCp::Refused`, so it has
    /// no corresponding phone trace record. A dedicated trace record is not
    /// implemented. Refusals are observable only through this counter and the
    /// error logged beside each increment.
    pub cp_link_refusals: std::sync::atomic::AtomicU64,
    /// Production inserts previews only through the descriptor handoff listener.
    /// The testing feature gates `TokenStore::put`, `put_for_session` and
    /// `HeldPreview::new`. On the sender, the same restriction gates raw
    /// `SCM_RIGHTS` APIs, leaving only `hand_over(VerifiedPreview)` in production.
    /// An absent config key derives a handoff socket. A config constructed in
    /// code can omit the socket, leaving this store empty.
    pub previews: crate::preview::TokenStore,
    pub dictation: crate::dictation::DictationIngressStore,
    /// An absent helper socket key derives a path through
    /// [`crate::config::default_wg_helper_socket_beside`], so configuration cannot
    /// disable the helper by omitting it. Revocation depends on whether the helper
    /// is installed, established by connecting to it. The helper requires a desk
    /// install and is outside the deploy bundle allowlist.
    pub wg_helper_socket: PathBuf,
    /// Broadcast revocations to every open connection. The device-keyed
    /// [`App::direct`] map retains only the newest sender, so closing through that
    /// map would leave a device's other sessions active. Each connection subscribes
    /// and checks its device id.
    ///
    /// No subscribers is a valid state. The registry removal already happened,
    /// so a subsequent handshake by the revoked device is refused regardless.
    pub revoked: tokio::sync::broadcast::Sender<String>,
    /// The state returned by [`Served`] retains the resolved desk socket path,
    /// so callers can connect without reproducing config derivation. Desk
    /// requests close revoked devices' connections and manage pairing sessions.
    ///
    /// An absent config key derives a path, as for [`App::wg_helper_socket`].
    /// Omitting the key cannot disable the desk socket.
    pub admin_socket: PathBuf,
    /// The phone-reachable HTTPS origin. App origins use the same host with
    /// their own port through `proto::app::app_origin`.
    pub tunel_origin: String,
    /// Open a relay when the control plane reports an app ready, and close it
    /// when the control plane reports the app stopped, preserving per-app origins.
    pub relays: crate::app_relay::AppRelays,
    /// Tests can synthesize device tunnel addresses using this prefix. Production
    /// configs leave it `None`. Retain it here because connection handlers receive
    /// this state rather than the original [`crate::config::Config`].
    pub test_tunnel_address_base: Option<String>,
    /// Root terminals manage these sessions over the admin socket. Each session
    /// holds at most one pending phone request. See [`crate::pairing_session`].
    pub pairing: crate::pairing_session::PairingSessions,
    /// Connections share one replay log. A captured signed command can be
    /// replayed on a new connection, so a per-session set would not prevent it.
    /// Every [`crate::session::SessionState`] receives a reference to the log,
    /// which takes its own lock.
    ///
    /// The control plane independently logs and checks commands forwarded to it.
    /// The Unix socket's configurable peer check does not replace replay checks.
    /// Neither daemon relies on the other as the sole replay enforcer.
    pub nonces: Arc<proto::freshness::NonceLog>,
}

/// The refusal retention window is twice the client's 15s reconnect ceiling. A
/// shorter window could expire between retries after the 0.5s, 1s, 2s, 4s, 8s,
/// 15s backoff ramp, so no retry would fall inside the window and be closed
/// before msg2. This window covers the ramp but lets the schema-refusal message
/// be sent again promptly. Reopening a stale app is a new "first refusal" for
/// the operator, but the daemon cannot distinguish it from an automatic retry.
const REFUSAL_COOLOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// The entry cap bounds memory even if the registry exceeds the expected
/// personal-device count. Enrolment already limits admission to this set.
const REFUSAL_CAP: usize = 32;

/// Send the first schema refusal only after the Noise handshake, so its
/// encrypted explanation cannot disclose enrolment to unauthenticated callers.
/// The client resets backoff on msg2, however, so refusing after msg2 on every
/// attempt would repeat a full handshake and registry read every half second.
/// Other permanent refusals occur before msg2 and permit backoff.
///
/// Close recently refused devices before msg2 on subsequent attempts, allowing
/// the client to back off after it has received the first explanation.
///
/// Only registry-resolved keys are admitted: generating keypairs alone cannot
/// grow the map without an operator-issued enrolment token. Also cap the map
/// and evict the oldest entry to bound larger registries.
///
/// Pass `now` explicitly so tests can advance time without sleeping.
pub struct RecentRefusals {
    seen: std::sync::Mutex<HashMap<Vec<u8>, std::time::Instant>>,
    window: std::time::Duration,
    cap: usize,
}

impl Default for RecentRefusals {
    fn default() -> Self {
        Self::new(REFUSAL_COOLOFF, REFUSAL_CAP)
    }
}

impl RecentRefusals {
    pub fn new(window: std::time::Duration, cap: usize) -> Self {
        Self {
            seen: std::sync::Mutex::new(HashMap::new()),
            window,
            cap,
        }
    }

    pub fn is_recent(&self, key: &[u8], now: std::time::Instant) -> bool {
        let seen = self.seen.lock().expect("refusal set poisoned");
        seen.get(key)
            .is_some_and(|at| now.duration_since(*at) < self.window)
    }

    pub fn note(&self, key: &[u8], now: std::time::Instant) {
        let mut seen = self.seen.lock().expect("refusal set poisoned");
        let window = self.window;
        seen.retain(|_, at| now.duration_since(*at) < window);
        if !seen.contains_key(key) {
            while seen.len() >= self.cap {
                let Some(oldest) = seen
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                seen.remove(&oldest);
            }
        }
        seen.insert(key.to_vec(), now);
    }

    /// The method exposes the retained count so tests can verify the memory
    /// bound.
    pub fn len(&self) -> usize {
        self.seen.lock().expect("refusal set poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Deny resources by default and allow same-origin resources needed by the
/// PWA, including `/app.js`, `/ws` and `/vapid-pub.txt`. The app uses no inline
/// or evaluated script, so scripts need neither `unsafe-inline` nor
/// `unsafe-eval`.
///
/// The `frame-src 'self'` directive permits same-origin preview documents at
/// `/preview/<token>` with daemon-provided headers. It excludes `blob:` and
/// `data:` documents created by page code. The `frame-ancestors 'none'`
/// directive instead prevents other pages from embedding the PWA.
///
/// Apps use separate ports on this host so they cannot access the origin
/// holding device keys. The [`security_csp`] function permits this host on any
/// HTTPS port only in `frame-src`. Relays limit listening ports, and the phone
/// applies its app sandbox only to the app port range.
const SECURITY_CSP: &str = "default-src 'none'; \
script-src 'self'; \
connect-src 'self'; \
img-src 'self'; \
style-src 'self' 'unsafe-inline'; \
font-src 'self'; \
manifest-src 'self'; \
worker-src 'self'; \
base-uri 'none'; \
form-action 'none'; \
frame-ancestors 'none'; \
frame-src 'self'; \
object-src 'none'";

/// Build once in [`serve`].
fn security_csp(app_host: Option<&str>) -> String {
    match app_host {
        Some(host) => SECURITY_CSP.replace(
            "frame-src 'self';",
            &format!("frame-src 'self' https://{host}:*;"),
        ),
        None => SECURITY_CSP.to_string(),
    }
}

async fn security_headers(
    axum::extract::State(csp): axum::extract::State<axum::http::header::HeaderValue>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::header::HeaderValue;
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("content-security-policy", csp);
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    // Revalidate the app shell to avoid stale HTTP responses. The service
    // worker controls offline caching. Device keys remain in IndexedDB and are
    // never served as HTTP resources, so this policy does not expose them.
    h.insert("cache-control", HeaderValue::from_static("no-cache"));
    resp
}

/// PDF previews have a separate policy from the PWA shell. The app's own viewer
/// (`VIEWER_CSP`) fetches these bytes. A preview URL opened directly is a
/// top-level document in the engine's native PDF viewer.
///
/// The `default-src 'none'` directive denies scripts, fetches, fonts and workers.
/// Resident-written bytes on the device-key origin must not gain access to
/// `/ws` or app storage. Inline styles and `data:` images remain allowed:
/// CSS cannot execute script, and a data URL makes no request to this origin.
///
/// Specify `form-action` and `base-uri` explicitly because neither falls back
/// to `default-src`.
///
/// Omit CSP `sandbox`: on top-level documents it disables plugins, including
/// the native PDF viewer. On 29 August 2026, the Linux WebKit simulator rendered
/// no native PDF in framed or top-level probes, so those tests could not
/// detect the resulting loss of viewing on a phone. The `application/pdf`
/// type with `nosniff` prevents non-PDF bytes from rendering as a page.
const PREVIEW_CSP_PDF: &str = "default-src 'none'; \
style-src 'unsafe-inline'; \
img-src data:; \
frame-ancestors 'self'; \
form-action 'none'; \
base-uri 'none'";

/// The in-app PDF viewer page. The `sandbox` directive makes the document an
/// opaque origin by its own response, so it holds even when the page is opened
/// without the frame's `sandbox` attribute.
const VIEWER_CSP: &str = "sandbox allow-scripts; default-src 'none'; \
script-src 'self'; \
style-src 'unsafe-inline'; \
img-src blob: data:; \
frame-ancestors 'self'; \
form-action 'none'; \
base-uri 'none'";

/// The four fixed viewer files, as (URL path, path under `pwa_dir`, is page).
/// Nothing else is served by these routes and no directory is listed.
const VIEWER_FILES: [(&str, &str, bool); 4] = [
    ("/pdf-viewer.html", "pdf-viewer.html", true),
    ("/pdf-viewer.js", "pdf-viewer.js", false),
    ("/pdfjs/pdf.min.mjs", "pdfjs/pdf.min.mjs", false),
    (
        "/pdfjs/pdf.worker.min.mjs",
        "pdfjs/pdf.worker.min.mjs",
        false,
    ),
];

/// Serve one viewer file with its own headers. `ServeFile` supplies
/// `Last-Modified` and answers a matching `If-Modified-Since` with 304, and the
/// headers are set on every answer, a 304 included.
fn viewer_routes<S: Clone + Send + Sync + 'static>(pwa_dir: &std::path::Path) -> axum::Router<S> {
    let mut router = axum::Router::new();
    for (url, rel, page) in VIEWER_FILES {
        let file = pwa_dir.join(rel);
        router = router.route(
            url,
            axum::routing::get(move |req: axum::extract::Request| {
                serve_viewer_file(file.clone(), page, req)
            }),
        );
    }
    router
}

async fn serve_viewer_file(
    file: std::path::PathBuf,
    page: bool,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::http::header::HeaderValue;
    let mut resp = match tower_http::services::ServeFile::new(file)
        .try_call(req)
        .await
    {
        Ok(r) => r.map(axum::body::Body::new),
        Err(_) => {
            return axum::response::IntoResponse::into_response(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    if !resp.status().is_success() && resp.status() != axum::http::StatusCode::NOT_MODIFIED {
        return resp;
    }
    let h = resp.headers_mut();
    h.insert("cache-control", HeaderValue::from_static("no-cache"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if page {
        h.insert(
            "content-type",
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        h.insert(
            "content-security-policy",
            HeaderValue::from_static(VIEWER_CSP),
        );
        h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    } else {
        h.insert("content-type", HeaderValue::from_static("text/javascript"));
        h.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    }
    resp
}

/// The function rejects unsupported kinds rather than serving an inline
/// `application/octet-stream` fallback. The handoff already permits only `pdf`,
/// but serving still requires a recognized description of the bytes.
fn preview_content_type(kind: &str) -> Option<&'static str> {
    match kind {
        proto::payload::PREVIEW_KIND_PDF => Some("application/pdf"),
        _ => None,
    }
}

enum Wanted {
    /// The server ignores unsupported range syntax and serves the whole file.
    Whole,
    /// Both byte positions are inclusive and within the file.
    Range { start: u64, end: u64 },
    /// The server reports a valid range outside the file rather than serving
    /// the whole file.
    Unsatisfiable,
}

/// Support a single `bytes=` range. Return `Wanted::Whole` for unsupported
/// syntax, including multiple ranges. HTTP permits ignoring `Range`, and this
/// avoids implementing multipart bodies for preview requests.
///
/// Return `Wanted::Unsatisfiable` for a valid range outside the file, a
/// zero-length suffix or a range on an empty file. Serving the whole document
/// for an out-of-bounds request could cause a viewer to insert those bytes
/// at the requested offset.
fn wanted_range(header: Option<&str>, len: u64) -> Wanted {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Wanted::Whole;
    };
    if spec.contains(',') {
        return Wanted::Whole;
    }
    let Some((from, to)) = spec.split_once('-') else {
        return Wanted::Whole;
    };
    let (from, to) = (from.trim(), to.trim());
    // Even `bytes=0-` has no first byte in an empty file.
    if len == 0 {
        return Wanted::Unsatisfiable;
    }
    let last = len - 1;
    match (from, to) {
        // A suffix range takes the final N bytes, clamped to the whole file.
        ("", suffix) => match suffix.parse::<u64>() {
            Ok(0) => Wanted::Unsatisfiable,
            Ok(n) => Wanted::Range {
                start: len.saturating_sub(n),
                end: last,
            },
            Err(_) => Wanted::Whole,
        },
        (start, "") => match start.parse::<u64>() {
            Ok(start) if start <= last => Wanted::Range { start, end: last },
            Ok(_) => Wanted::Unsatisfiable,
            Err(_) => Wanted::Whole,
        },
        (start, end) => match (start.parse::<u64>(), end.parse::<u64>()) {
            // Treat reversed bounds as malformed syntax, which is ignored, rather
            // than a valid but unsatisfiable range.
            (Ok(start), Ok(end)) if start > end => Wanted::Whole,
            (Ok(start), Ok(_)) if start > last => Wanted::Unsatisfiable,
            (Ok(start), Ok(end)) => Wanted::Range {
                start,
                end: end.min(last),
            },
            _ => Wanted::Whole,
        },
    }
}

fn dictation_routes() -> axum::Router<ServeState> {
    use axum::routing::{delete, post};
    axum::Router::new()
        .route("/:token/chunk/:seq", post(dictation_chunk))
        .route("/:token/finish/:seq", post(dictation_finish))
        .route("/:token", delete(dictation_cancel))
        .fallback(|| async { axum::http::StatusCode::NOT_FOUND })
        .layer(axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                let mut response = next.run(request).await;
                response.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
}

async fn dictation_chunk(
    axum::extract::State(state): axum::extract::State<ServeState>,
    path: Result<axum::extract::Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: axum::extract::Request,
) -> axum::http::StatusCode {
    use axum::http::StatusCode;
    let Ok(axum::extract::Path((token, seq))) = path else {
        return StatusCode::NOT_FOUND;
    };
    let store = &state.app.dictation;
    if !store.contains(&token) {
        return StatusCode::NOT_FOUND;
    }
    if request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        != Some("application/octet-stream")
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE;
    }
    let Ok(seq) = seq.parse::<u32>() else {
        store.cancel(&token);
        return StatusCode::CONFLICT;
    };
    match store
        .body(
            &token,
            request.into_body(),
            proto::dictation::DICTATION_MAX_BODY_BYTES,
        )
        .await
    {
        Ok(pcm) => store.append(&token, seq, pcm),
        Err(status) => status,
    }
}

async fn dictation_finish(
    axum::extract::State(state): axum::extract::State<ServeState>,
    path: Result<axum::extract::Path<(String, String)>, axum::extract::rejection::PathRejection>,
    request: axum::extract::Request,
) -> axum::http::StatusCode {
    use axum::http::StatusCode;
    let Ok(axum::extract::Path((token, seq))) = path else {
        return StatusCode::NOT_FOUND;
    };
    let store = &state.app.dictation;
    if !store.contains(&token) {
        return StatusCode::NOT_FOUND;
    }
    let Ok(seq) = seq.parse::<u32>() else {
        store.cancel(&token);
        return StatusCode::CONFLICT;
    };
    match store.body(&token, request.into_body(), 0).await {
        Ok(_) => store.finish(&token, seq),
        Err(status) => status,
    }
}

async fn dictation_cancel(
    axum::extract::State(state): axum::extract::State<ServeState>,
    path: Result<axum::extract::Path<String>, axum::extract::rejection::PathRejection>,
    request: axum::extract::Request,
) -> axum::http::StatusCode {
    let Ok(axum::extract::Path(token)) = path else {
        return axum::http::StatusCode::NOT_FOUND;
    };
    let store = &state.app.dictation;
    if !store.contains(&token) {
        return axum::http::StatusCode::NOT_FOUND;
    }
    match store.body(&token, request.into_body(), 0).await {
        Ok(_) => store.cancel(&token),
        Err(status) => status,
    }
}

/// Never log a preview token, including on failure. It authorizes access to
/// a resident's file until expiry, while the journal retains logs longer than
/// the token window. Refusals disclose no token, path or reason. Stream errors
/// in [`preview_body`] may log only the I/O error, not the token, path or URL.
///
/// Move the redeemed `Arc<File>` into the response's
/// [`crate::preview::PreviewBytes`]. In-flight responses may finish after token
/// expiry rather than truncating midway. Keep no clone outside the response
/// body. Dropping it releases its descriptor reference, whether the response
/// was drained, abandoned or never polled.
/// Concurrent requests share the handoff descriptor through `Arc` while each
/// reader retains an independent offset.
async fn serve_preview(
    axum::extract::State(app): axum::extract::State<Arc<App>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::http::StatusCode;

    let Some(held) = app.previews.redeem(&token) else {
        return refuse();
    };
    let Some(content_type) = preview_content_type(held.kind()) else {
        return refuse();
    };
    let len = held.len();
    let range = headers.get("range").and_then(|v| v.to_str().ok());

    let (status, start, want, content_range) = match wanted_range(range, len) {
        Wanted::Whole => (StatusCode::OK, 0, len, None),
        Wanted::Range { start, end } => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{len}")),
        ),
        Wanted::Unsatisfiable => {
            return preview_response(
                StatusCode::RANGE_NOT_SATISFIABLE,
                content_type,
                Some(format!("bytes */{len}")),
                0,
                axum::body::Body::empty(),
            )
        }
    };

    // The `into_reader_at` method clamps to the verified length, preventing
    // an arithmetic error here from widening the read.
    let sent = want.min(len);
    preview_response(
        status,
        content_type,
        content_range,
        sent,
        preview_body(held.into_reader_at(start, want)),
    )
}

/// Stream bounded chunks rather than allocating the full response. Thirty
/// concurrent requests for a `PREVIEW_MAX_BYTES` file would otherwise reserve
/// nearly a gibibyte in the daemon holding device keys. A HEAD request would
/// allocate a body that hyper discards.
///
/// This chunk size amortizes `spawn_blocking` overhead over each read. A
/// maximum-size preview takes a few hundred blocking tasks.
///
/// Expose the constant so tests can span a chunk boundary without copying a
/// value that could change and leave them testing only a single chunk.
pub const PREVIEW_CHUNK_BYTES: usize = 64 * 1024;

/// Read on blocking threads so regular-file I/O cannot stall the async
/// runtime and its other connections. The handoff requires `S_ISREG`, ruling
/// out device descriptors that can produce bytes indefinitely.
fn preview_body(reader: crate::preview::PreviewBytes) -> axum::body::Body {
    let chunks = futures_util::stream::try_unfold(reader, |mut reader| async move {
        let read = tokio::task::spawn_blocking(move || {
            // Fill the chunk across short reads so filesystem read lengths do not
            // determine chunk boundaries.
            let mut buf = vec![0u8; PREVIEW_CHUNK_BYTES];
            let mut filled = 0;
            while filled < buf.len() {
                match std::io::Read::read(&mut reader, &mut buf[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(err),
                }
            }
            buf.truncate(filled);
            Ok((reader, buf))
        })
        .await;
        let (reader, chunk) = match read {
            Ok(Ok(pair)) => pair,
            // Headers have already been sent, so a read failure aborts the body
            // instead of sending a refusal. Log the error to diagnose incomplete
            // previews, but never log the token, path or URL. The journal outlives
            // the capability window.
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "reading a preview's bytes failed mid-response");
                return Err(err);
            }
            Err(err) => {
                tracing::warn!(error = %err, "the task reading a preview's bytes did not finish");
                return Err(std::io::Error::other(err));
            }
        };
        if chunk.is_empty() {
            Ok(None)
        } else {
            Ok(Some((chunk, reader)))
        }
    });
    axum::body::Body::from_stream(chunks)
}

/// The function returns the same empty 404 without preview headers for unknown,
/// expired or swept tokens and unsupported kinds. Distinct replies would reveal
/// whether a token existed. A failed preview must be requested again from the
/// file.
///
/// Stream read failures occur after headers were sent and cannot use this
/// refusal. They abort the response and are logged in [`preview_body`].
fn refuse() -> axum::response::Response {
    (axum::http::StatusCode::NOT_FOUND, ()).into_response()
}

/// Set preview headers outside the PWA middleware so that it cannot overwrite them.
fn preview_response(
    status: axum::http::StatusCode,
    content_type: &'static str,
    content_range: Option<String>,
    content_length: u64,
    body: axum::body::Body,
) -> axum::response::Response {
    use axum::http::header::HeaderValue;

    let mut resp = axum::response::Response::new(body);
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert("content-type", HeaderValue::from_static(content_type));
    // A streamed body cannot report its length. Declare the clamped read length
    // so truncation produces a short response that hyper aborts instead of a
    // document the client could mistake for complete.
    h.insert("content-length", HeaderValue::from(content_length));
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(PREVIEW_CSP_PDF),
    );
    // Use `no-store` for capability URLs over resident-written files so shared
    // caches and phone storage do not retain copies beyond authorization expiry.
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    // Request inline viewing without inventing a filename: the daemon receives
    // only a descriptor and does not have the source path.
    h.insert("content-disposition", HeaderValue::from_static("inline"));
    // Suppress `Referer` so links followed out of the document cannot disclose
    // the capability URL.
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    // Advertise byte-range support so a paging PDF viewer need not fetch the
    // entire document first.
    h.insert("accept-ranges", HeaderValue::from_static("bytes"));
    if let Some(content_range) = content_range {
        if let Ok(value) = HeaderValue::from_str(&content_range) {
            h.insert("content-range", value);
        }
    }
    resp
}

/// The deadline bounds Close-frame delivery below systemd's default 90s stop
/// timeout, which neither daemon unit overrides. After this wait, drop
/// unresponsive connections even though they receive a reset. A wedged client
/// must not delay a deploy restart until systemd kills the process.
pub const DRAIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Signal registration belongs to `main.rs`. Tests call [`serve`] in process,
/// where starting a server must not install a process-wide handler. Tests
/// trigger shutdown directly to measure draining without signalling themselves.
#[derive(Clone)]
pub struct Shutdown {
    /// The sender retains the stop value for connections subscribing after
    /// shutdown starts. A broadcast could miss those connections and leave
    /// their sockets open. Repeated triggers have the same effect as one.
    flag: Arc<tokio::sync::watch::Sender<bool>>,
    /// Each upgraded WebSocket retains a receiver until it finishes. Hyper stops
    /// tracking upgraded sockets, so HTTP draining alone could finish while
    /// Close frames remain queued. The sender's `closed()` waits for every guard.
    open: Arc<tokio::sync::watch::Sender<()>>,
}

impl Shutdown {
    pub fn new() -> Self {
        // Drop initial receivers. Connections subscribe explicitly, and the open
        // channel must count no connections before the first guard is acquired.
        let (flag, _) = tokio::sync::watch::channel(false);
        let (open, _) = tokio::sync::watch::channel(());
        Self {
            flag: Arc::new(flag),
            open: Arc::new(open),
        }
    }

    /// Shutdown can be triggered repeatedly from any thread.
    pub fn trigger(&self) {
        // Use `send_replace` because `send` stores nothing with no receivers.
        // A stop before the serving task is first polled must remain available
        // to later subscribers rather than being lost.
        self.flag.send_replace(true);
    }

    /// The method uses `wait_for` on the current value so a trigger before
    /// future creation also completes the wait. A `changed()` wait would miss
    /// it. Take a cloned `self` so the future is `'static` for
    /// `with_graceful_shutdown`.
    pub async fn fired(self) {
        let mut rx = self.flag.subscribe();
        // This future retains a sender, so the channel cannot close during the wait.
        let _ = rx.wait_for(|stopping| *stopping).await;
    }

    /// The caller holds the guard until the connection finishes writing so
    /// draining waits for it.
    pub fn open_guard(&self) -> tokio::sync::watch::Receiver<()> {
        self.open.subscribe()
    }

    pub async fn connections_closed(&self) {
        self.open.closed().await;
    }
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

/// Shutdown is separate from [`App`]: it belongs to a running server, and some
/// callers construct app state without serving it. The `FromRef` impl lets
/// `serve_preview` continue extracting only `State<Arc<App>>`.
#[derive(Clone)]
pub struct ServeState {
    pub app: Arc<App>,
    pub shutdown: Shutdown,
}

impl axum::extract::FromRef<ServeState> for Arc<App> {
    fn from_ref(state: &ServeState) -> Self {
        state.app.clone()
    }
}

pub struct Served {
    pub addr: SocketAddr,
    pub http_addr: SocketAddr,
    pub https_addr: SocketAddr,
    pub handle: tokio::task::JoinHandle<()>,
    /// Trigger draining of both HTTP listeners and the HTTPS listener, sending
    /// Close frames to WebSockets. The [`Served::handle`] completes after draining
    /// or its deadline. The main process triggers this from signals, and tests
    /// trigger it directly.
    pub shutdown: Shutdown,
    /// The app state lets tests check the schema-refusal memory bound. Closed
    /// connections alone cannot prove that unenrolled keys inserted no entries.
    pub app: Arc<App>,
}

pub async fn serve(cfg: Config) -> anyhow::Result<Served> {
    let keys = if cfg.keys_path.exists() {
        Keys::load(&cfg.keys_path)?
    } else {
        let k = Keys::generate();
        k.save(&cfg.keys_path)?;
        tracing::info!(
            noise_pub = hex::encode(&k.noise_pub),
            "generated server keys"
        );
        k
    };
    let vapid_pem = std::fs::read(&cfg.vapid_key_path)
        .map_err(|e| anyhow::anyhow!("reading VAPID key {}: {e}", cfg.vapid_key_path.display()))?;
    let handshake_timeout = std::time::Duration::from_millis(
        std::env::var("TUNNELD_HANDSHAKE_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(10_000),
    );
    let (cp_tx, cp_rx) = mpsc::channel(1024);
    let (updater_tx, updater_rx) = mpsc::channel(1024);
    // Bind relays on the HTTPS host with the same certificate so an app origin
    // differs from the PWA origin only by port.
    let https_listen_addr: SocketAddr = cfg.https_listen.parse()?;
    let relays = crate::app_relay::AppRelays::new(
        https_listen_addr.ip(),
        &std::fs::read(&cfg.tls_cert_path).map_err(|e| {
            anyhow::anyhow!("reading TLS cert {}: {e}", cfg.tls_cert_path.display())
        })?,
        &std::fs::read(&cfg.tls_key_path)
            .map_err(|e| anyhow::anyhow!("reading TLS key {}: {e}", cfg.tls_key_path.display()))?,
        &cfg.wg.subnet_base,
    )?;
    let csp_header = axum::http::header::HeaderValue::from_str(&security_csp(
        crate::app_relay::app_host(&cfg.tunel_origin()).as_deref(),
    ))?;
    let app = Arc::new(App {
        hub: Mutex::new(Hub::new(cfg.replay_cap)),
        keys,
        registry_path: cfg.registry_path.clone(),
        cp_tx,
        updater_tx,
        deploy_decisions: crate::deploy_decline::DeployDecisions::new(cfg.card_socket.as_deref()),
        direct: Mutex::new(HashMap::new()),
        dictation_direct: Mutex::new(HashMap::new()),
        answers: Default::default(),
        wg: cfg.wg.clone(),
        vapid_pem,
        registry_lock: Mutex::new(()),
        handshake_timeout,
        refusals: RecentRefusals::default(),
        cp_link_refusals: std::sync::atomic::AtomicU64::new(0),
        dictation: crate::dictation::DictationIngressStore::default(),
        // Always use `Clock::system`. The injectable clock is test-only so a
        // stopped clock cannot prevent expiry in production. Tests shorten the
        // token windows with `preview_expiry_ms` rather than changing the clock.
        // Neither installer writes that override, so shipped windows remain intact.
        previews: match cfg.preview_expiry_ms {
            Some(ms) => crate::preview::TokenStore::expiring_in(
                crate::preview::Clock::system(),
                std::time::Duration::from_millis(ms),
            ),
            None => crate::preview::TokenStore::new(crate::preview::Clock::system()),
        },
        wg_helper_socket: cfg.wg_helper_socket_path(),
        // Lagging receivers reread the registry. A missed revocation id already
        // has its identity removed there. Size the broadcast buffer above the
        // expected concurrent connection count.
        revoked: tokio::sync::broadcast::channel(64).0,
        admin_socket: cfg.admin_socket_path(),
        tunel_origin: cfg.tunel_origin(),
        relays,
        test_tunnel_address_base: cfg.test_tunnel_address_base.clone(),
        pairing: Default::default(),
        nonces: Arc::new(proto::freshness::NonceLog::open(
            &cfg.nonce_log_path(),
            proto::freshness::FRESHNESS_WINDOW_MS,
        )?),
    });

    // Create shutdown before spawning tasks so all listeners and connections
    // observe the same trigger, including a signal immediately after startup.
    let shutdown = Shutdown::new();
    let state = ServeState {
        app: app.clone(),
        shutdown: shutdown.clone(),
    };

    if cfg.unix_socket.exists() {
        std::fs::remove_file(&cfg.unix_socket)?;
    }
    let unix = tokio::net::UnixListener::bind(&cfg.unix_socket)?;
    // The group-traversable 0710 state directory alone does not grant access
    // to a socket created under the daemon's umask. Set the socket's group
    // permissions before `run_unix` can accept connections.
    widen_socket_to_link_group(&cfg.unix_socket, "control-plane");
    let tcp = tokio::net::TcpListener::bind(&cfg.listen).await?;
    let addr = tcp.local_addr()?;

    let router = axum::Router::new()
        .route("/ws", axum::routing::get(crate::ws::ws_handler))
        .with_state(state.clone());

    let ca_pem = std::fs::read(&cfg.ca_cert_path).unwrap_or_default();
    let http_router = axum::Router::new().route(
        "/ca.crt",
        axum::routing::get(move || {
            let ca = ca_pem.clone();
            async move {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "application/x-x509-ca-cert",
                    )],
                    ca,
                )
            }
        }),
    );
    let http_tcp = tokio::net::TcpListener::bind(&cfg.http_listen).await?;
    let http_addr = http_tcp.local_addr()?;

    // Browsers require HTTPS for service workers, WebCrypto and installation.
    // Protect the IndexedDB device keys against script injection with the PWA's
    // security headers: restrict scripts and connections, disallow inline/eval
    // scripts, and prevent embedding the PWA.
    //
    // Code-based pairing fetches the Noise public key over the HTTPS origin
    // trusted through the installed CA and WireGuard tunnel. Use `no-store` so a
    // cached key cannot refer to a server identity that has been replaced.
    let server_key = serde_json::json!({ "server_pub_hex": hex::encode(&app.keys.noise_pub) });
    let https_router = axum::Router::new()
        .route("/ws", axum::routing::get(crate::ws::ws_handler))
        .fallback_service(tower_http::services::ServeDir::new(&cfg.pwa_dir))
        .layer(axum::middleware::from_fn_with_state(
            csp_header,
            security_headers,
        ))
        // Register after `.layer`: Axum wraps only earlier routes, and the PWA
        // middleware would overwrite preview CSP and `no-store` while still serving
        // a successful response. The served-header test in `tests/serve.rs` checks
        // this ordering.
        .route("/preview/:token", axum::routing::get(serve_preview))
        .merge(viewer_routes(&cfg.pwa_dir))
        // Keep this route after the layer too, since the PWA middleware would
        // replace the required `no-store` with `no-cache`.
        .route(
            "/server-key",
            axum::routing::get(move || {
                let body = server_key.clone();
                async move {
                    (
                        [
                            (axum::http::header::CACHE_CONTROL, "no-store"),
                            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                        ],
                        axum::Json(body),
                    )
                }
            }),
        )
        .nest("/dictation", dictation_routes())
        .with_state(state.clone());
    let tls_config = axum_server::tls_openssl::OpenSSLConfig::from_pem_file(
        &cfg.tls_cert_path,
        &cfg.tls_key_path,
    )?;
    let https_handle = axum_server::Handle::new();
    // Clone before passing the handle to the server. The axum-server crate
    // requests graceful shutdown through this handle rather than a future.
    let https_stop = https_handle.clone();
    // Bind here so an occupied port returns an address-bearing error from
    // `serve` and exits the daemon. If axum-server binds internally, a
    // `Handle::listening` waiter arriving after a bind failure can wait forever,
    // leaving a running daemon with no HTTPS listener. Use the same tokio bind
    // as the crate to preserve socket options.
    let https_tcp = tokio::net::TcpListener::bind(https_listen_addr)
        .await
        .map_err(|e| anyhow::anyhow!("binding the https listener on {https_listen_addr}: {e}"))?;
    let https_addr = https_tcp.local_addr()?;
    let https_server = axum_server::from_tcp(https_tcp.into_std()?)
        // A reply spans several TLS records, and Nagle would hold the tail of it
        // until the phone's delayed ACK.
        .acceptor(
            axum_server::tls_openssl::OpenSSLAcceptor::new(tls_config)
                .acceptor(axum_server::accept::NoDelayAcceptor::new()),
        )
        .handle(https_handle)
        // Supply the peer address to link enrolment with its WireGuard peer.
        // Complete device removal needs that address to remove both identities.
        .serve(https_router.into_make_service_with_connect_info::<SocketAddr>());

    // Bind before serving so an early preview handoff after restart finds its
    // socket ready. Log bind failure and continue: losing preview access must
    // not take down the operator's tunnel connection as well.
    let preview_listener = match cfg.preview_socket.as_deref() {
        Some(path) => match crate::preview::bind(path) {
            Ok(listener) => {
                // Log the resolved path at boot. Preview failures have no cause-bearing
                // wire response, so the journal is needed to diagnose a missing handoff
                // listener and identify the path derived from an absent config key.
                tracing::info!(path = %path.display(), "preview handoff socket bound");
                Some(listener)
            }
            Err(err) => {
                tracing::error!(
                    path = %path.display(),
                    error = %err,
                    "could not bind the preview handoff socket; no file can be previewed"
                );
                None
            }
        },
        None => {
            // The `Config::load` function fills absent keys with a sibling of
            // `unix_socket`. Only a config constructed in code can reach this disabled
            // branch.
            tracing::info!("preview handoff is off (no preview_socket)");
            None
        }
    };
    let previews = app.previews.clone();

    // Log admin bind failures because no wire response reports them. Continue
    // serving the tunnel so losing desk administration does not also remove
    // the operator's connection to the machine.
    let admin_listener = match bind_admin_socket(&app.admin_socket) {
        Ok(listener) => {
            tracing::info!(path = %app.admin_socket.display(), "desk admin socket bound");
            Some(listener)
        }
        Err(err) => {
            tracing::error!(
                path = %app.admin_socket.display(),
                error = %err,
                "could not bind the desk admin socket; a desk revoke cannot close a live connection"
            );
            None
        }
    };
    let admin_app = app.clone();

    let cp_app = app.clone();
    let updater_app = app.clone();
    let card_socket = cfg.card_socket.clone();
    let (cp_peer_check, how) = cfg.resolved_peer_check();
    let dictation_peer_check = cp_peer_check.clone();
    let dictation_store = app.dictation.clone();
    let dictation_listener = match crate::dictation_link::bind(&cfg.dictation_socket_path()) {
        Ok(listener) => Some(listener),
        Err(err) => {
            tracing::error!(error = %err, "dictation socket unavailable");
            None
        }
    };
    // Log whether the peer check is defaulted, configured or disabled. A
    // control-plane connection failure has no cause-bearing wire response, so
    // this startup record is needed to diagnose the effective setting.
    match (cp_peer_check.as_deref(), how) {
        (Some(unit), "default") => tracing::info!(
            unit,
            "control-plane socket peer check is on by default (no cp_peer_check in the config)"
        ),
        (Some(unit), _) => tracing::info!(unit, "control-plane socket peer check is configured"),
        (None, _) => tracing::info!(
            "control-plane socket peer check is off (cp_peer_check = false in the config)"
        ),
    }
    // Keep the futures outside `select!` so shutdown can await them after the
    // selection. A future owned by a branch would be dropped when another
    // branch completed, resetting its open connections instead of draining.
    let ws_server = axum::serve(
        tcp,
        // Supply connect info on both WebSocket listeners. A missing peer-address
        // extractor fails at request time with HTTP 500, preventing upgrades.
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .tcp_nodelay(true)
    .with_graceful_shutdown(shutdown.clone().fired())
    .into_future();
    let ca_server = axum::serve(http_tcp, http_router)
        .with_graceful_shutdown(shutdown.clone().fired())
        .into_future();
    let stop = shutdown.clone();
    let handle = tokio::spawn(async move {
        // Pin locally so selection can borrow the futures and draining can await them.
        tokio::pin!(ws_server, ca_server, https_server);
        let stopping = tokio::select! {
            r = &mut ws_server => { tracing::error!(?r, "ws server exited"); false },
            r = &mut ca_server => { tracing::error!(?r, "ca http server exited"); false },
            r = &mut https_server => { tracing::error!(?r, "https server exited"); false },
            () = crate::cplink::run_unix(cp_app, unix, cp_rx, cp_peer_check, crate::cplink::read_proc_cgroup) => { tracing::error!("cp link exited"); false },
            () = crate::dictation_link::run(dictation_store.clone(), dictation_listener, dictation_peer_check, crate::cplink::read_proc_cgroup) => { tracing::error!("dictation link exited"); false },
            // Poll the updater loop here so aborting `Served::handle` during test
            // teardown also stops it. A separately spawned loop would outlive the abort.
            // With senders retained by app state, ordinary operation keeps this loop or
            // its no-updater fallback running until the server task is dropped.
            () = crate::cardlink::run(updater_app, card_socket, updater_rx) => { tracing::error!("updater link exited"); false },
            // Poll the preview listener here so aborting `Served::handle` also
            // releases its listener and held descriptors. With no listener, this
            // future remains pending instead of reporting an unexpected exit.
            () = serve_previews(preview_listener, previews) => { tracing::error!("preview handoff listener exited"); false },
            // Poll the admin listener here so aborting `Served::handle` also stops
            // accepting desk connections.
            () = serve_admin(admin_app, admin_listener) => { tracing::error!("desk admin listener exited"); false },
            // Only an explicit stop begins graceful draining. Dropping the link
            // and handoff loops can discard queued commands. Drain the three HTTP
            // servers and their upgraded connections so phones receive Close frames.
            () = stop.clone().fired() => {
                tracing::info!("asked to stop; draining open connections");
                true
            },
        };
        dictation_store.shutdown();
        if !stopping {
            return;
        }
        // The two axum servers were
        // given shutdown futures when constructed.
        https_stop.graceful_shutdown(Some(DRAIN_DEADLINE));
        // Allow the axum-server deadline to fire before this outer timeout so
        // simultaneous timers do not race to report completion. The outer limit
        // also bounds the other two servers, whose graceful drain has no deadline.
        let drained = tokio::time::timeout(DRAIN_DEADLINE + std::time::Duration::from_secs(1), async {
            let (ws, ca, https) = tokio::join!(ws_server, ca_server, https_server);
            for (which, result) in [("ws", ws), ("ca http", ca), ("https", https)] {
                if let Err(err) = result {
                    tracing::warn!(server = which, error = %err, "a listener ended in an error while stopping");
                }
            }
            // Hyper stops tracking upgraded sockets before their connection tasks
            // finish. Wait for their guards so process exit does not discard buffered
            // Close frames and reset the phones.
            stop.connections_closed().await;
        })
        .await;
        match drained {
            Ok(()) => tracing::info!("stopped"),
            Err(_) => tracing::warn!(
                deadline = ?DRAIN_DEADLINE,
                "stopped with a connection still open; it is dropped rather than closed"
            ),
        }
    });
    Ok(Served {
        addr,
        http_addr,
        https_addr,
        handle,
        shutdown,
        app,
    })
}

/// Remain pending without a listener. Returning would make `select!` report
/// an unexpected listener exit on hosts with handoff disabled or bind failure.
async fn serve_previews(
    listener: Option<tokio::net::UnixListener>,
    previews: crate::preview::TokenStore,
) {
    match listener {
        Some(listener) => crate::preview::serve(listener, previews).await,
        None => std::future::pending().await,
    }
}

/// The externally tagged `{"revoked": "<id>"}` representation is compatible
/// with desk callers. Reject unknown fields so misspelt requests cannot be
/// acknowledged without performing the intended operation.
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum AdminRequest {
    Revoked(String),
    OpenPairing(OpenPairing),
    ApprovePairing(ApprovePairing),
    ClosePairing(ClosePairing),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenPairing {
    peer_ip: std::net::IpAddr,
    name: String,
    ttl_ms: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovePairing {
    session: String,
    code: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosePairing {
    session: String,
}

fn to_line(response: AdminResponse) -> serde_json::Value {
    serde_json::to_value(response).unwrap_or_default()
}

async fn answer_admin(app: &App, req: AdminRequest) -> serde_json::Value {
    use crate::pairing_session::{ApproveOutcome, CloseOutcome};
    match req {
        AdminRequest::Revoked(device_id) => {
            // The desk removed the registry identity after any required peer
            // removal in its separate process. Broadcast this final step to close
            // every connection for the device, including multiple connections on
            // one phone. No subscribers means there are no connections to notify.
            let heard = app.revoked.send(device_id.clone()).unwrap_or(0);
            tracing::info!(
                device = %device_id,
                connections = heard,
                "the desk asked for a device's connections to be closed"
            );
            to_line(AdminResponse {
                ok: true,
                error: None,
            })
        }
        AdminRequest::OpenPairing(open) => {
            match app.pairing.open(
                open.peer_ip,
                &open.name,
                std::time::Duration::from_millis(open.ttl_ms),
                &app.wg.subnet_base,
                std::time::Instant::now(),
            ) {
                Ok(session) => {
                    tracing::info!(peer = %open.peer_ip, "the desk opened a pairing session");
                    serde_json::json!({ "session": session })
                }
                Err(refusal) => serde_json::json!({ "refused": refusal.as_wire() }),
            }
        }
        AdminRequest::ApprovePairing(approve) => {
            // Acquire the registry lock before the pairing-session lock and retain
            // both through code matching, enrolment and request consumption. Neither
            // session close nor another pairing may split that transaction.
            let _guard = app.registry_lock.lock().await;
            let mut address_noted = false;
            let outcome = app.pairing.approve(
                &approve.session,
                &approve.code,
                std::time::Instant::now(),
                |name, request, from| enrol_paired(app, name, request, from, &mut address_noted),
            );
            match outcome {
                ApproveOutcome::Paired { device_id } => {
                    tracing::info!(device = %device_id, address_noted, "paired by a code typed at the desk");
                    // An enrolled device with `address_noted: false` still needs its tunnel
                    // address recorded before setup can finish.
                    serde_json::json!({ "paired": device_id, "address_noted": address_noted })
                }
                ApproveOutcome::WrongCode { tries_left } => {
                    serde_json::json!({ "refused": "wrong_code", "tries_left": tries_left })
                }
                ApproveOutcome::NoRequest => serde_json::json!({ "refused": "no_request" }),
                ApproveOutcome::NoSession => serde_json::json!({ "refused": "no_session" }),
                ApproveOutcome::EnrolFailed(error) => {
                    tracing::warn!(%error, "a code matched and the registry refused the keys");
                    serde_json::json!({ "refused": "enrol_failed", "error": error })
                }
            }
        }
        AdminRequest::ClosePairing(close) => match app.pairing.close(&close.session) {
            CloseOutcome::Cancelled => serde_json::json!({ "closed": "cancelled" }),
            CloseOutcome::AlreadyPaired { device_id } => {
                serde_json::json!({ "closed": "already_paired", "device_id": device_id })
            }
        },
    }
}

/// The caller holds the registry lock. Record the address before reporting
/// pairing so desk setup can finish without another connection. Address
/// recording may still fail after successful enrolment, reported separately
/// through `address_noted`.
fn enrol_paired(
    app: &App,
    name: &str,
    request: &crate::pairing_session::Request,
    from: std::net::IpAddr,
    address_noted: &mut bool,
) -> anyhow::Result<crate::registry::Device> {
    let device = {
        let mut reg = crate::registry::Registry::load_or_create(&app.registry_path)?;
        reg.enroll(name, &request.noise_pub, &request.sign_pub)?
    };
    let now = proto::frame::now_ms();
    let noted = match app.test_tunnel_address_base.as_deref() {
        Some(base) => crate::ws::note_test_connection(
            &app.registry_path,
            &device.device_id,
            base,
            &app.wg.subnet_base,
            now,
        ),
        None => crate::ws::note_connection(
            &app.registry_path,
            &device.device_id,
            from,
            &app.wg.subnet_base,
            now,
        ),
    };
    // Read back the record: `note_seen` can decline an address without an
    // error, and setup needs to know whether an address was actually stored.
    *address_noted = match noted {
        Ok(()) => crate::registry::Registry::load_or_create(&app.registry_path)
            .map(|reg| {
                reg.device(&device.device_id)
                    .is_some_and(|d| d.last_ip.is_some())
            })
            .unwrap_or(false),
        Err(err) => {
            tracing::warn!(device = %device.device_id, error = %err, "could not note the paired device's address");
            false
        }
    };
    Ok(device)
}

/// The `ok` field acknowledges broadcasting, not delivery to a connection.
/// There may be no subscribers. The desk has already removed the registry
/// identity, so a device that missed the broadcast fails its next handshake.
#[derive(serde::Serialize)]
struct AdminResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// The byte cap bounds `read_until` allocation when a sender omits the newline.
/// Even on the root-only admin socket, unbounded input could exhaust memory in
/// the device-key daemon, and the OOM killer may kill a different process.
/// Requests contain only identifiers, a bounded device name and pairing
/// parameters, leaving ample space within this cap.
const ADMIN_MAX_REQUEST_BYTES: u64 = 4 * 1024;

/// The deadline bounds the entire request read. A sender trickling bytes can
/// evade a per-read timeout, while the byte cap alone cannot bound elapsed
/// time.
const ADMIN_CONNECTION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The function keeps the admin socket at 0600 for the daemon owner and root.
/// Unlike `cp.sock` and the preview socket, desk commands need no shared-group
/// access. The state directory is traversable by `tunel-link` residents so they
/// can stage updates. Granting those residents access to this socket would let
/// one revoked-id request close the operator's phone sessions. A non-root desk
/// client would require a group residents do not share.
///
/// Set the umask before bind: a socket starts at `0777 & !umask`, and a later
/// chmod would leave an access window under a permissive umask. Reapply the
/// final mode after creation so permissions do not rely solely on the
/// process-global umask.
fn bind_admin_socket(path: &std::path::Path) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;

    if path.exists() {
        std::fs::remove_file(path)?;
    }
    // SAFETY: `umask` reads and replaces a process-global value and cannot
    // fail. Restored immediately, whether or not the bind succeeded.
    let previous = unsafe { libc::umask(0o077) };
    let bound = tokio::net::UnixListener::bind(path);
    unsafe {
        libc::umask(previous);
    }
    let listener = bound?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Remain pending if binding failed, as [`serve_previews`] does. Returning
/// would make `select!` report an unexpected listener exit.
async fn serve_admin(app: Arc<App>, listener: Option<tokio::net::UnixListener>) {
    let Some(listener) = listener else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        let (stream, _addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(error = %err, "desk admin socket: accept failed; stopping");
                return;
            }
        };
        let app = app.clone();
        // Process each connection independently so a silent caller does not
        // delay the next caller until its own deadline.
        tokio::spawn(async move {
            if let Err(err) = handle_admin_connection(&app, stream).await {
                tracing::warn!(error = %err, "desk admin socket: a connection ended with an error");
            }
        });
    }
}

/// Close after one request line and one response line.
async fn handle_admin_connection(app: &App, stream: tokio::net::UnixStream) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read_half);
    let mut line = Vec::new();
    let read = tokio::time::timeout(ADMIN_CONNECTION_DEADLINE, async {
        let mut limited = (&mut reader).take(ADMIN_MAX_REQUEST_BYTES + 1);
        limited.read_until(b'\n', &mut line).await
    })
    .await;

    let response = match read {
        // A clean close sends no request. Best-effort desk probes need only
        // establish that something is listening, so do not answer them.
        Ok(Ok(0)) => return Ok(()),
        Ok(Ok(_)) if !line.ends_with(b"\n") => to_line(AdminResponse {
            ok: false,
            error: Some(format!(
                "request exceeded {ADMIN_MAX_REQUEST_BYTES} bytes without a newline"
            )),
        }),
        Ok(Ok(_)) => match serde_json::from_slice::<AdminRequest>(&line) {
            Ok(req) => answer_admin(app, req).await,
            Err(err) => to_line(AdminResponse {
                ok: false,
                error: Some(format!("unreadable request: {err}")),
            }),
        },
        Ok(Err(err)) => return Err(err.into()),
        Err(_) => to_line(AdminResponse {
            ok: false,
            error: Some(format!(
                "no complete request within {ADMIN_CONNECTION_DEADLINE:?}"
            )),
        }),
    };

    let mut out = serde_json::to_vec(&response)?;
    out.push(b'\n');
    write_half.write_all(&out).await?;
    write_half.flush().await?;
    Ok(())
}

/// The group name matches `install.sh`, which adds both `tunneld` and the
/// operator account running `tunel-cp`. The group grants socket access between
/// accounts whose private state directories are otherwise inaccessible to each
/// other. Members can traverse known paths in the 0710 state directory without
/// listing it. Socket permissions grant access to control-plane and handoff
/// paths.
const CP_LINK_GROUP: &str = "tunel-link";

/// Grant the control plane's `tunel-link` group access at mode 0660. The
/// daemon's `UMask=0077` otherwise creates owner-only sockets even when the
/// state directory permits group traversal.
///
/// Use `what` to identify an unreachable socket in logs. Permission failures
/// are not fatal: development and dry-run installs can lack the group and use
/// one account for both daemons. Installed multi-account servers need the
/// logged error to diagnose failed group assignment.
pub(crate) fn widen_socket_to_link_group(path: &std::path::Path, what: &str) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660)) {
        tracing::warn!(
            path = %path.display(),
            socket = what,
            error = %e,
            "failed to chmod socket to 0660; the control plane may not be able to connect"
        );
        return;
    }

    match lookup_group_gid(CP_LINK_GROUP) {
        Some(gid) => {
            // SAFETY: `path` comes from a `PathBuf` we just bound and chmod'd
            // above; the only failure mode here is a permission/ownership
            // error from the kernel, reported via errno below.
            let rc = match cstring_path(path) {
                Some(c_path) => unsafe { libc::chown(c_path.as_ptr(), u32::MAX, gid) },
                None => -1,
            };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                // An existing group indicates an intended shared channel. Failed group
                // assignment leaves the control plane getting EACCES in its own journal,
                // which cannot explain the ownership failure. Log an error with the remedy
                // here, rather than the warning used for a missing development group.
                tracing::error!(
                    path = %path.display(),
                    socket = what,
                    group = CP_LINK_GROUP,
                    error = %err,
                    "could not set the {what} socket's group, so the control plane cannot connect: \
                     chgrp {CP_LINK_GROUP} {} and confirm this daemon's user is a member of it, \
                     then restart tunneld.service",
                    path.display()
                );
            }
        }
        None => {
            tracing::warn!(
                group = CP_LINK_GROUP,
                socket = what,
                "group not found; leaving the socket's group unchanged \
                 (expected on a development box or a DRY_RUN install — install.sh \
                 creates this group on a real install)"
            );
        }
    }
}

/// Return `None` rather
/// than propagating a socket-permission error through server startup, matching
/// the nonfatal permission policy.
fn cstring_path(path: &std::path::Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

fn lookup_group_gid(name: &str) -> Option<libc::gid_t> {
    let c_name = std::ffi::CString::new(name).ok()?;
    // SAFETY: `getgrnam` returns either null or a pointer into libc's static
    // buffer; we only read fields out of it before any other libc call that
    // could reuse that buffer (this function makes none).
    let grp = unsafe { libc::getgrnam(c_name.as_ptr()) };
    if grp.is_null() {
        None
    } else {
        Some(unsafe { (*grp).gr_gid })
    }
}

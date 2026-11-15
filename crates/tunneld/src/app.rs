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
    /// A device's signed `deploy_response` or `deploy_enroll` (and, once its
    /// signed arm in `session.rs` exists, `deploy_commit`),
    /// bound for the updater over `card.sock`. Beside `cp_tx` for the same
    /// reason: both are the one door out of a WebSocket connection handler
    /// into a link this daemon keeps to another process. Always has a
    /// receiver — either `cardlink::run`'s redial loop when `card_socket`
    /// is configured, or its no-updater fallback when it is not, which
    /// answers a `Response` with a refusal rather than leaving the phone to
    /// wonder whether its approval was lost — so `ws.rs`'s `Effect::
    /// ToUpdater` arm never blocks on an absent updater.
    pub updater_tx: mpsc::Sender<TunToUpdater>,
    pub direct: Mutex<HashMap<String, mpsc::Sender<ServerMsg>>>,
    /// Dictation results belong to the exact browser connection that began
    /// the request, not merely to its enrolled device. A phone may have the
    /// installed app and a Safari tab open at once; routing by device alone
    /// would hand the final to whichever connection happened to connect last.
    pub dictation_direct: Mutex<HashMap<(String, String), mpsc::Sender<ServerMsg>>>,
    /// Which connection asked each question the control plane will answer: a
    /// tail, a page of history, a read, a preview, a usage check. Narrower
    /// than [`App::direct`] for the reason `dictation_direct` is: a device
    /// with two connections open is reachable there only through its newest,
    /// and an answer delivered to the other one is discarded by a page that
    /// never asked. An uncorrelated answer still takes the device route.
    pub answers: crate::answers::AnswerRoutes,
    pub wg: crate::config::WgParams,
    pub vapid_pem: Vec<u8>,
    /// Serializes each connection handler's load-modify-save sequence
    /// against the registry file, so two concurrent pairings (or a pairing
    /// racing a `SetPush`) can't interleave their read-modify-write and lose
    /// an update (e.g. both allocating wg IP `.2`).
    ///
    /// Deliberately NOT a cache of the `Registry` itself: `tunneld
    /// issue-token` runs as a separate process that writes `registry.json`
    /// directly while the daemon is running, so every guarded section must
    /// still `Registry::load_or_create` from disk to see tokens issued
    /// out-of-process. The mutex only orders the daemon's own connections
    /// against each other; it says nothing about the file's on-disk state.
    pub registry_lock: Mutex<()>,
    /// Wall-clock budget for a connection to complete its Noise handshake
    /// (Hello → msg1 → … → session). An unauthenticated client that opens a
    /// socket and then stalls is dropped after this, so slow-loris style
    /// connection holding can't pin file descriptors / tasks and starve the
    /// live watch/kill channel. Sourced from `TUNNELD_HANDSHAKE_TIMEOUT_MS`
    /// (default 10s) in `serve`.
    pub handshake_timeout: std::time::Duration,
    /// Enrolled devices whose stale-schema resume has just been refused, so
    /// the next one from the same device can be closed cheaply. See
    /// [`RecentRefusals`].
    pub refusals: RecentRefusals,
    /// Count of everything `cplink` refused on the control-plane link: a
    /// message `handle_cp` refused because it named (or, through a
    /// mismatched frame, smuggled) the `update` channel, and a connection
    /// `run_unix` refused at accept because the configured peer check did
    /// not pass. The refused connection is the louder signal of the two —
    /// it means something is actively probing the socket, not just sending
    /// a malformed message on one already open — so both are counted the
    /// same way rather than the connection-level case being quieter.
    /// Test-facing and log-facing only: nothing today carries this into a
    /// trace the operator's phone can read, because `TunToCp::Refused` is
    /// shaped for a *device's* frame refused at the WS boundary (it is
    /// addressed by `device_id` and its `RefusedCommand` vocabulary is the
    /// eight signed kinds plus two unsigned ones `session.rs` validates) and
    /// neither a forged cp-link message nor a refused connection has a
    /// device or one of those command shapes. Giving this its own visible
    /// trace record is real follow-on work, not done here; this counter and
    /// the `tracing::error!` beside every increment are the honest, scoped
    /// version of "the operator can see this happened" until that follow-on
    /// exists.
    pub cp_link_refusals: std::sync::atomic::AtomicU64,
    /// The previews handed over by the control plane and the tokens that
    /// redeem them. Empty, and never written to, on a host with no
    /// `preview_socket` configured.
    ///
    /// **The handoff listener is the only writer, and the types say so.** The
    /// store's writers — `TokenStore::put`, `put_for_session` and
    /// `HeldPreview::new` — are behind this crate's `testing` feature, which
    /// no production build enables, so the only way a preview reaches this map
    /// is a descriptor read off the handoff socket. That is the receiving half
    /// of the same rule `tunel-cp` keeps on the sending half, where the raw
    /// `SCM_RIGHTS` senders are gated so that `hand_over(VerifiedPreview)` is
    /// the only route to the wire.
    pub previews: crate::preview::TokenStore,
    pub dictation: crate::dictation::DictationIngressStore,
    /// Where the root WireGuard helper is dialled when a device asks for
    /// another device to be removed.
    ///
    /// Always a path, never an `Option`: an absent config key derives one (see
    /// [`crate::config::default_wg_helper_socket_beside`]), so "off" is not a
    /// state a config file expresses. What decides whether a revoke can remove
    /// a peer is whether the helper is *installed* — it is a desk install,
    /// outside the deploy bundle's allowlist — and that question is answered
    /// by dialling, not by reading a config.
    pub wg_helper_socket: PathBuf,
    /// The ids of devices whose access has just been taken away.
    ///
    /// A broadcast rather than a lookup in [`App::direct`], and the difference
    /// is the whole point: `direct` is keyed by device and `insert` replaces,
    /// so a device holding two open connections has only its newest reachable
    /// there — and a revoke that closed one of two is a revoked phone still
    /// carrying a live session. Every connection subscribes and checks for
    /// itself, so the unit closed is the connection rather than the entry in a
    /// map.
    ///
    /// A send with no subscribers is not a failure: it is a server with no
    /// device connected, which is the ordinary state of one at four in the
    /// morning. The removal has already happened in the registry by then, and
    /// a handshake from a removed identity is refused whether or not anything
    /// heard this.
    pub revoked: tokio::sync::broadcast::Sender<String>,
    /// Where this daemon listens for the desk's instructions — today, one
    /// line naming a device whose open connections are to be hung up.
    ///
    /// Held here rather than only in the `Config` the daemon was started from
    /// because [`Served`] hands back this state and not that config: a caller
    /// that has to open the door needs to be told where it is, and a path
    /// derived at startup is one nothing else can recompute without repeating
    /// the derivation.
    ///
    /// Always a path, never an `Option`, for [`App::wg_helper_socket`]'s
    /// reason: an absent config key derives one, so "no desk door" is not a
    /// state a configuration file expresses.
    pub admin_socket: PathBuf,
    /// The origin this daemon serves the app from, `https://<host>:<port>`,
    /// as a phone reaches it. An app's origin is this host with the app's
    /// own port (`proto::app::app_origin`).
    pub tunel_origin: String,
    /// The listeners giving each open app its own origin, opened when the
    /// control plane says an app is ready and closed when it says it stopped.
    pub relays: crate::app_relay::AppRelays,
    /// The prefix a device's tunnel address is invented from at enrolment,
    /// when a config names one.
    ///
    /// `None` on every server: it is a test knob, and what it exists for is
    /// written where it is declared ([`crate::config::Config`]). Held here
    /// rather than read from a `Config` because the connection handler that
    /// applies it has this state and not that file.
    pub test_tunnel_address_base: Option<String>,
    /// The pairing session a root terminal opens over the desk socket, and
    /// the one request a phone may hold in it. See
    /// [`crate::pairing_session`] for every guard.
    pub pairing: crate::pairing_session::PairingSessions,
    /// The signed commands already carried out, so that none of them can be
    /// carried out a second time.
    ///
    /// One log for the whole daemon rather than one per connection: a captured
    /// payload is replayed on a *new* connection, so a set that lived with the
    /// session it was first seen on would refuse nothing at all. Handed to
    /// every [`crate::session::SessionState`] at construction, and shared by
    /// reference — the log takes its own lock.
    ///
    /// This is `tunneld`'s copy. The control plane keeps its own beside its
    /// trace store and checks the subset of commands that reach it, because
    /// the link between the two is a loopback socket with no authentication of
    /// its own and neither process may be the only enforcer.
    pub nonces: Arc<proto::freshness::NonceLog>,
}

/// How long a device stays noted after being refused for its schema version.
///
/// Twice the client's own reconnect ceiling (15 s), which is what makes the
/// window worth having: a refused client ramps 0.5 s → 1 → 2 → 4 → 8 → 15 and
/// then sits at 15, so a window shorter than that ceiling would expire between
/// every pair of attempts and buy nothing. Two ceilings is long enough that
/// the ramp completes inside one window, and short enough that the sentence is
/// re-offered promptly — which matters, because a reopened app that is still
/// stale is a fresh "first refusal" from the operator's side and the server
/// has no way to tell it from a retry.
const REFUSAL_COOLOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// Ceiling on the noted set. Sized well above any plausible enrolment; it is a
/// backstop, not the primary bound (see [`RecentRefusals`]).
const REFUSAL_CAP: usize = 32;

/// Devices told, in words, that their schema is too old — and when.
///
/// The refusal itself has to be sent *after* the Noise handshake completes:
/// it is encrypted, and a check that answered earlier would tell whoever can
/// open a socket something about who is enrolled. But the client resets its
/// reconnect backoff the moment it reads msg2, so a client refused after msg2
/// never backs off at all — it completes a full handshake and a registry read,
/// is refused, and comes back half a second later, for as long as the app is
/// open. Every other permanent refusal bails before msg2 and therefore does
/// back off.
///
/// So the *next* attempt from a device already refused is closed before msg2,
/// which puts that client back on the retry path its own backoff already
/// covers. The first refusal is untouched and still carries the sentence; the
/// silence of the ones after it is only affordable because of that.
///
/// Bounded twice over, deliberately. An entry is written only for a key the
/// registry resolved, so no unenrolled sender can put anything here — a
/// keypair is free, an enrolment costs a one-time token from the operator.
/// And the map is capped on top of that, evicting the oldest, so a registry
/// larger than expected cannot grow it without limit either.
///
/// `now` is passed in rather than read here, so the window can be tested
/// without a test that sleeps.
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

    /// Whether this key was refused recently enough that the next handshake
    /// with it need not be completed.
    pub fn is_recent(&self, key: &[u8], now: std::time::Instant) -> bool {
        let seen = self.seen.lock().expect("refusal set poisoned");
        seen.get(key)
            .is_some_and(|at| now.duration_since(*at) < self.window)
    }

    /// Records a refusal, expiring what has aged out and evicting the oldest
    /// if the cap is still reached.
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

    /// How many keys are held. Test-facing: the bound is the point of this
    /// type, and a bound nothing counts is a bound nothing checks.
    pub fn len(&self) -> usize {
        self.seen.lock().expect("refusal set poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Response security headers for the PWA/HTTPS surface. `default-src 'none'`
/// with an explicit per-directive allowlist: same-origin scripts/styles/
/// images/workers/manifest only, same-origin `connect-src` for the `wss:`
/// `/ws` link and the `/vapid-pub.txt` fetch, no framing, no plugins, no
/// `base`/`form` hijacking. The document loads one external same-origin module
/// (`/app.js`) and no inline or `eval`'d script, so `script-src 'self'` needs
/// no `'unsafe-inline'`/`'unsafe-eval'`.
///
/// `frame-src 'self'` is the one thing this document may embed, and it is here
/// for the preview: a file a resident wrote is served from this same origin at
/// `/preview/<token>` and framed by the app. It admits same-origin documents
/// only — no `blob:`, no `data:` — so what the app frames is always something
/// this daemon served with headers of its own, never a document the page
/// constructed for itself. `frame-ancestors 'none'` is untouched and still
/// says nothing may frame *the app*; the two directives point in opposite
/// directions and neither weakens the other.
///
/// An app opened from the phone is framed too, and it is cross-origin by
/// design: it is served from this daemon's own host on a port of its own
/// (`crate::app_relay`), so that it can never reach the origin holding this
/// device's keys. [`security_csp`] adds that host, with any port, to
/// `frame-src` and nothing else; which ports actually answer is the relay's
/// business, and the phone writes the frame's sandbox only for an app port.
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

/// [`SECURITY_CSP`] with `frame-src` widened to `https://<app_host>:*`, the
/// origins apps are served from. Built once, in [`serve`]. `None` (an origin
/// naming no host) leaves the policy as it is.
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
    // Force revalidation rather than silently serving a stale app shell: the
    // service worker owns offline caching explicitly, and no HTTP-served
    // resource is secret (device keys live only in IndexedDB, never on the
    // wire), so `no-cache` is a safe, explicit policy.
    h.insert("cache-control", HeaderValue::from_static("no-cache"));
    resp
}

/// The policy a preview is served under, and the reason it cannot be the
/// app's.
///
/// A preview is a PDF and nothing else, delivered by a **top-level**
/// navigation to the engine's own viewer. The app's policy is written for the
/// app's own shell and is not this document's to inherit, so this response
/// carries one of its own, and it grants as little as a response can:
///
/// * `default-src 'none'` — no script, no fetch, no font, no worker. The
///   bytes are a file a *model* wrote, served from the origin that holds this
///   device's enrolment key, so whatever an engine makes of them must not be
///   able to reach anything, least of all `/ws` or the app's own storage.
/// * `style-src 'unsafe-inline'` and `img-src data:` — the two concessions
///   the policy has always carried. Inline CSS cannot execute, and `data:` is
///   not a request to this origin.
/// * `frame-ancestors 'self'` — nothing outside this origin may frame it.
///
/// **`form-action` and `base-uri` are spelled out because neither falls back to
/// `default-src`.** That is why [`SECURITY_CSP`] lists both.
///
/// **No `sandbox`, deliberately.** A CSP `sandbox` on a top-level document
/// disables plugins in that context, which is what a PDF viewer is, and no
/// engine in this project's test layers draws a PDF at all, so the loss would
/// first be seen on the operator's phone. `x-content-type-options: nosniff`
/// beside `application/pdf` is what keeps bytes that are not a PDF from being
/// laid out as a page.
const PREVIEW_CSP_PDF: &str = "default-src 'none'; \
style-src 'unsafe-inline'; \
img-src data:; \
frame-ancestors 'self'; \
form-action 'none'; \
base-uri 'none'";

/// The media type a kind is served as.
///
/// `HeldPreview::kind` is a string off the handoff socket, which already
/// refuses every kind but `pdf`. This is the second place that word is read,
/// and it stops rather than falling back to `application/octet-stream`,
/// because a fallback would be this daemon serving bytes it has no description
/// for, `content-disposition: inline` telling the browser to display them, and
/// nothing having decided that was safe.
fn preview_content_type(kind: &str) -> Option<&'static str> {
    match kind {
        proto::payload::PREVIEW_KIND_PDF => Some("application/pdf"),
        _ => None,
    }
}

/// One byte range, resolved against a known length.
enum Wanted {
    /// The whole file: no `Range`, or one this daemon does not interpret.
    Whole,
    /// `bytes start-end` inclusive, both inside the file.
    Range { start: u64, end: u64 },
    /// A `Range` that named nothing inside the file.
    Unsatisfiable,
}

/// What a `Range` header asks for, against a file of `len` bytes.
///
/// Deliberately narrow. It understands the one form a viewer actually sends —
/// a single `bytes=` range — and answers `Whole` to everything else, which is
/// always a valid HTTP response to a request carrying a `Range`. A multi-range
/// request would need a `multipart/byteranges` body, and inventing one to
/// serve a preview no client asks that way of is more surface than the feature
/// is worth.
///
/// `Unsatisfiable` is for a well-formed range that named nothing in the file —
/// a start past the last byte, a zero-length suffix, any range at all against
/// an empty file. That is the case a client must be told about rather than
/// quietly handed the whole document: a viewer that asked for byte 10 of a
/// ten-byte file and got all ten would splice them in at the wrong offset.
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
    // An empty file satisfies no range at all; `bytes=0-` against zero bytes
    // has no first byte to name.
    if len == 0 {
        return Wanted::Unsatisfiable;
    }
    let last = len - 1;
    match (from, to) {
        // `bytes=-N`: the final N bytes, clamped to the whole file.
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
            // A last-byte before the first is a malformed spec, not an
            // unsatisfiable one, and a malformed `Range` is ignored.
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

/// Serves the file a token names, under [`PREVIEW_CSP_PDF`].
///
/// **Nothing here logs the token, and nothing may.** The token *is* the
/// capability — it is the only thing between a URL and a resident's file — and
/// `tunneld` traces to a journal that outlives any window this store keeps. A
/// log line naming it turns a ten-minute capability into a permanent one in a
/// file nothing expires. That includes the failure paths, where the urge to
/// say which token was refused is strongest. The refusal carries no token, no
/// path and no reason to the caller, and the one `warn!` this route can reach —
/// on the stream's error path in [`preview_body`] — names an I/O error and
/// nothing else, which is what a journal may keep.
///
/// **The descriptor is handed to the body, and outlives this function.**
/// `redeem` hands back a clone holding the open file; `into_reader_at` moves
/// that `Arc<File>` into the [`crate::preview::PreviewBytes`] the body streams
/// from, so it lives for as long as the client takes to drain the response —
/// not for the length of one blocking read. That is deliberate and inside the
/// store's own rule: **a response already in flight may outlive its token**,
/// because a response cannot be truncated halfway. What the rule forbids is
/// *stashing* one, and nothing here does — the clone is reachable only from
/// this response's body and goes when the body does, whether it was drained,
/// abandoned or never polled at all. The `Arc` is what makes that affordable:
/// every request over one token shares the descriptor the handoff delivered,
/// so concurrency multiplies readers and offsets, never open files.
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

    // `into_reader_at` clamps both arguments to the verified length, so the
    // arithmetic above cannot widen what is read even if it is wrong.
    let sent = want.min(len);
    preview_response(
        status,
        content_type,
        content_range,
        sent,
        preview_body(held.into_reader_at(start, want)),
    )
}

/// How much of a preview is read per chunk.
///
/// The body is **streamed, not buffered**, and that is a bound rather than a
/// nicety. Buffering reserves the whole response before any of it is written,
/// so thirty concurrent requests against one entirely legitimate
/// `PREVIEW_MAX_BYTES` token would put close to a gibibyte resident in the
/// daemon that terminates the phone's Noise session and holds every device
/// key — and a `HEAD` would reserve a body hyper immediately discards.
/// Streaming makes the cost per request this constant instead of the file's
/// length.
///
/// Sized to be worth a `spawn_blocking` hop: a preview at the ceiling is a few
/// hundred of them, which is nothing beside the reads themselves.
///
/// Public so a test can size a file *across* it rather than against a number
/// copied here — a chunk boundary that moved would otherwise leave the test
/// that spans it reading a single chunk and asserting nothing.
pub const PREVIEW_CHUNK_BYTES: usize = 64 * 1024;

/// A preview's bytes as a body, read a chunk at a time off a blocking thread.
///
/// The descriptor is an ordinary file — `receive_one` refuses anything that is
/// not `S_ISREG`, so this cannot be a device that never ends — but a read of
/// one still blocks, and blocking a runtime thread on it would stall every
/// other connection this daemon is serving.
fn preview_body(reader: crate::preview::PreviewBytes) -> axum::body::Body {
    let chunks = futures_util::stream::try_unfold(reader, |mut reader| async move {
        let read = tokio::task::spawn_blocking(move || {
            // Filled rather than read once: a short read is ordinary and a
            // chunk per `read` call would make the chunk size a property of
            // the filesystem instead of a decision here.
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
            // The one place this route logs. A failure here is invisible to
            // the caller — the headers are already sent, so the body simply
            // stops and hyper aborts the response — and an unreadable preview
            // with nothing in the journal is a screen that goes blank for no
            // recorded reason. The error is named and *only* the error: not
            // the token, not the path, not the URL. The token is the
            // capability, and a journal outlives every window the store keeps.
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

/// The one refusal this route gives, for every reason it has.
///
/// Unknown token, expired token, swept token, a kind this daemon cannot serve:
/// all 404 with an empty body and no preview headers. Telling them apart would
/// tell a caller whether a token ever existed, and there is nothing a phone
/// could do with the difference — a preview that will not open is re-taken from
/// the file, not retried.
///
/// A read that *fails* does not arrive here and cannot: the body is streamed,
/// so by the time a read can fail the status and headers have been sent and
/// there is no refusal left to give. That case ends as an aborted response,
/// logged in [`preview_body`].
fn refuse() -> axum::response::Response {
    (axum::http::StatusCode::NOT_FOUND, ()).into_response()
}

/// A preview's response, with the headers it must carry set here rather than
/// anywhere a middleware could reach.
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
    // Set here because a streamed body has no length of its own to report.
    // It is the number the read is clamped to, so the two cannot disagree —
    // and if the file were truncated under us the stream ends short, hyper
    // aborts the response, and the client sees a failure rather than a
    // document that looks complete and is not.
    h.insert("content-length", HeaderValue::from(content_length));
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(PREVIEW_CSP_PDF),
    );
    // `no-store` rather than the app's `no-cache`: a preview is a capability
    // URL over a file that is being written by a resident, so neither a shared
    // cache nor the phone's own disk should keep a copy after the window that
    // authorized it has closed.
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    // Displayed, never downloaded, and with no filename: this daemon cannot
    // see the path the descriptor came from, so it has no name to offer and
    // must not invent one.
    h.insert("content-disposition", HeaderValue::from_static("inline"));
    // The URL contains the capability. A link followed out of the document
    // would otherwise send this whole URL to whatever it navigated to as a
    // `Referer`.
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    // Said explicitly, because a viewer that pages a PDF asks first whether it
    // may: without this it fetches the whole document instead.
    h.insert("accept-ranges", HeaderValue::from_static("bytes"));
    if let Some(content_range) = content_range {
        if let Ok(value) = HeaderValue::from_str(&content_range) {
            h.insert("content-range", value);
        }
    }
    resp
}

/// How long a stop waits for work already in flight before it stops waiting.
///
/// Neither unit sets `TimeoutStopSec`, so systemd's default (90 s) is the
/// outer bound on the whole stop; this is well inside it, because the only
/// thing being waited for is a Close frame reaching a phone on a local
/// tunnel. Past it a connection that has not taken the Close is dropped,
/// which is the reset this drain exists to avoid — bounded, so one wedged
/// client cannot hold a deploy's restart open until systemd kills it.
const DRAIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The stop signal, and the connections a stop still has to wait for.
///
/// **No signal handler is registered here.** Several test files call [`serve`]
/// in-process, and installing a handler is a process-wide effect that starting
/// a server has no business having — so `main.rs` is the one place that waits
/// on a signal, and it fires this. A test fires it directly, which is also the
/// only way the drain can be measured without sending the test binary a
/// signal.
#[derive(Clone)]
pub struct Shutdown {
    /// `true` once a stop has been asked for.
    ///
    /// A `watch` rather than a broadcast: a connection that subscribes *after*
    /// the trigger fired must still see it, or a phone that reconnects during
    /// the drain is left holding a socket nothing will ever close. Fired more
    /// than once is the same as fired once.
    flag: Arc<tokio::sync::watch::Sender<bool>>,
    /// One receiver per open WebSocket connection, held for that connection's
    /// whole life.
    ///
    /// Hyper stops tracking a connection the moment its socket is upgraded —
    /// the handler task that owns the WebSocket is spawned and nothing else in
    /// the process knows it exists — so the HTTP drain alone would report
    /// "drained" with every phone still attached, and the process would exit
    /// with the Close frames queued rather than written. `closed()` on this
    /// sender is what says the last one has gone.
    open: Arc<tokio::sync::watch::Sender<()>>,
}

impl Shutdown {
    pub fn new() -> Self {
        // Both initial receivers are dropped: the flag's readers all come from
        // `subscribe`, and `open` must read as "nothing attached" until a
        // connection attaches, or the drain would wait on a receiver nobody
        // holds.
        let (flag, _) = tokio::sync::watch::channel(false);
        let (open, _) = tokio::sync::watch::channel(());
        Self {
            flag: Arc::new(flag),
            open: Arc::new(open),
        }
    }

    /// Ask the daemon to finish. Idempotent, and safe from any thread.
    pub fn trigger(&self) {
        // `send_replace`, never `send`: `send` refuses — and stores nothing —
        // when the channel has no receiver at that instant, so a stop that
        // arrived before the serving task had been polled once would be
        // dropped on the floor and every later `fired()` would wait for a
        // trigger that had already been pulled. The stored value is what a
        // later subscriber reads, and it has to survive that gap.
        self.flag.send_replace(true);
    }

    /// Resolves once [`Shutdown::trigger`] has been called — **including when
    /// it was called before this future was created**, which is why it is
    /// `wait_for` on the current value and not `changed()`.
    ///
    /// Takes `self` (the type is `Clone`) so the future is `'static` and can be
    /// handed to `with_graceful_shutdown`.
    pub async fn fired(self) {
        let mut rx = self.flag.subscribe();
        // Errs only if every sender is gone, and this future holds one.
        let _ = rx.wait_for(|stopping| *stopping).await;
    }

    /// A token an open connection holds for as long as it is open. Dropping it
    /// is what tells the drain that this connection has finished writing.
    pub fn open_guard(&self) -> tokio::sync::watch::Receiver<()> {
        self.open.subscribe()
    }

    /// Resolves when every guard handed out by [`Shutdown::open_guard`] has
    /// been dropped — i.e. when no connection is still writing.
    pub async fn connections_closed(&self) {
        self.open.closed().await;
    }
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

/// What both routers hand their handlers: the state connections share, and the
/// stop signal a connection has to watch.
///
/// The signal is not a field of [`App`] because it belongs to a *run* of the
/// server rather than to the state connections share — several callers build
/// an `App` without ever serving one. `serve_preview` keeps its
/// `State<Arc<App>>` through the [`axum::extract::FromRef`] impl below.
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
    /// Fire this to stop the daemon: the two HTTP listeners drain, the HTTPS
    /// one is told to, every open WebSocket is sent a Close frame, and
    /// [`Served::handle`] resolves once they have gone. `main.rs` fires it
    /// from a signal; a test fires it directly.
    pub shutdown: Shutdown,
    /// The state the running daemon shares between connections. Handed back so
    /// a test can ask what a sequence of connections left behind — the refusal
    /// cool-off's bound is "an unenrolled sender writes nothing", and without
    /// this a test can only observe that both of its attempts were closed,
    /// which is true either way.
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
    // On the host the HTTPS listener binds, under the same certificate, so an
    // app's origin differs from this one by its port alone.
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
        // `Clock::system` and nothing else — the injectable clock is behind the
        // `testing` feature precisely so a daemon cannot be built with one that
        // stops. `preview_expiry_ms` moves the *windows* rather than the clock,
        // and is absent from every config either installer writes: it exists so
        // a story can watch a token stop working without waiting out the
        // minutes the shipped windows are, and a shorter shipped window is not
        // the thing that ships.
        previews: match cfg.preview_expiry_ms {
            Some(ms) => crate::preview::TokenStore::expiring_in(
                crate::preview::Clock::system(),
                std::time::Duration::from_millis(ms),
            ),
            None => crate::preview::TokenStore::new(crate::preview::Clock::system()),
        },
        wg_helper_socket: cfg.wg_helper_socket_path(),
        // Capacity, not a queue depth anybody waits on: a receiver that falls
        // this far behind is told it lagged and re-reads, and a revoked id it
        // missed is one whose identity is already out of the registry. Sized
        // well above the number of connections a personal server holds.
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

    // Made before anything is spawned, so the trigger handed back to the
    // caller is the one every connection and every listener is already
    // watching — a signal that arrives in the first millisecond of a restart
    // has to be seen by all of them, not by whichever half was built first.
    let shutdown = Shutdown::new();
    let state = ServeState {
        app: app.clone(),
        shutdown: shutdown.clone(),
    };

    if cfg.unix_socket.exists() {
        std::fs::remove_file(&cfg.unix_socket)?;
    }
    let unix = tokio::net::UnixListener::bind(&cfg.unix_socket)?;
    // AF_UNIX sockets are created with the process umask, not with a mode
    // that means anything about who else may connect, so `$PREFIX/state`
    // being 0710-group-tunel-link (install.sh) buys the control plane
    // nothing on its own: the socket file underneath still needs its own
    // group widened before that traversal grant is worth anything. Done
    // immediately after bind, before `run_unix` (spawned below) can accept a
    // connection, so there's no window where the socket exists without it.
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

    // HTTPS: `/ws` plus the static PWA directory. Browsers require a secure
    // context for service workers / WebCrypto / install, hence HTTPS-only.
    // Every response carries a restrictive security-header policy: the PWA
    // holds long-lived Noise/Ed25519 private keys in IndexedDB, so a strict
    // CSP (no cross-origin script/connect, no inline/eval script, no framing)
    // is the primary defense against a same-origin script-injection exfil.
    // The server's Noise public key, for a phone that pairs by code and so
    // has no pasted payload to pin it from. It is fetched over the HTTPS
    // origin the phone already trusts (the installed CA, over the tunnel it
    // scanned), and `no-store` so a cache can never answer for a server whose
    // key has since been replaced.
    let server_key = serde_json::json!({ "server_pub_hex": hex::encode(&app.keys.noise_pub) });
    let https_router = axum::Router::new()
        .route("/ws", axum::routing::get(crate::ws::ws_handler))
        .fallback_service(tower_http::services::ServeDir::new(&cfg.pwa_dir))
        .layer(axum::middleware::from_fn_with_state(
            csp_header,
            security_headers,
        ))
        // AFTER the layer, and that is the whole point. `security_headers`
        // *inserts* `content-security-policy` and `cache-control`, so a
        // preview registered above this line is served with the app's policy
        // and `no-cache` stamped over its own — silently, with a 200 and the
        // right bytes. Axum wraps only what was added before `.layer`, so this
        // route is the one response on the HTTPS surface that carries its own
        // policy. The test in `tests/serve.rs` that reads the policy off a
        // served response is what catches a move.
        .route("/preview/:token", axum::routing::get(serve_preview))
        // After the layer too, for a narrower reason than the preview's:
        // `security_headers` overwrites `cache-control` with `no-cache`, and
        // this answer must be `no-store`.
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
    // The stop side of the same handle. `axum_server` has no
    // `with_graceful_shutdown`: its drain is asked for through the handle,
    // which is why this one is cloned out before the serve future takes it.
    let https_stop = https_handle.clone();
    // Bound here rather than by `axum_server`, so a port that is taken is an
    // error from `serve` naming the address, and the daemon exits for its
    // manager to see. Left to the crate, a failed bind is announced only to a
    // `Handle::listening` waiter that already exists: one that arrives after
    // the serve task has failed waits for ever, and the daemon stays up with
    // no HTTPS listener and nothing in its log saying it is listening. The
    // tokio bind is the one the crate itself makes, so the socket options are
    // unchanged.
    let https_tcp = tokio::net::TcpListener::bind(https_listen_addr)
        .await
        .map_err(|e| anyhow::anyhow!("binding the https listener on {https_listen_addr}: {e}"))?;
    // Resolves the ephemeral `:0` port the tests ask for.
    let https_addr = https_tcp.local_addr()?;
    let https_server = axum_server::from_tcp(https_tcp.into_std()?)
        .acceptor(axum_server::tls_openssl::OpenSSLAcceptor::new(tls_config))
        .handle(https_handle)
        // With connect info, because the WebSocket handler has to know which
        // tunnel address a device arrives on. That address is the only link
        // between a phone's enrolment and its WireGuard peer, and removing a
        // device fully means removing both.
        .serve(https_router.into_make_service_with_connect_info::<SocketAddr>());

    // Bound before the daemon starts serving, so a preview handed over in the
    // first moments of a restart is not refused by a socket that is not there
    // yet. A failure to bind is logged rather than fatal: previews are one
    // screen, and refusing to start the tunnel over one would take the
    // operator's only link to the machine with it — which is the failure mode
    // a bad deploy already has no way back from.
    let preview_listener = match cfg.preview_socket.as_deref() {
        Some(path) => match crate::preview::bind(path) {
            Ok(listener) => {
                // Named at boot because the operator's log is the only place
                // a preview failure can be diagnosed from: there is no
                // `preview_refused` shape on the wire, so every cause reaches
                // a phone as the same silence. Since the path is now derived
                // when no config names one, this line is also the only
                // confirmation of which path was derived.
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
            // Not reachable from a config file: `Config::load` fills an
            // absent `preview_socket` with the sibling of `unix_socket`. This
            // arm is for a `Config` built in code that means to serve no
            // previews at all.
            tracing::info!("preview handoff is off (no preview_socket)");
            None
        }
    };
    let previews = app.previews.clone();

    // Bound beside the preview socket, and logged the same way, for the same
    // reason: with no shape on the wire that could report it, the operator's
    // log is the only place a door that failed to open can be named. Not
    // fatal either — the desk door is one command, and refusing to start the
    // tunnel over it would take the operator's only link to the machine with
    // it.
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
    // Named once, at startup, rather than left to be inferred from silence.
    // This is the one place an operator reading the log can confirm what
    // actually loaded, and there are three things to tell apart, not two: a
    // server protected because nobody said otherwise, one protected because
    // the config named the unit, and one deliberately unprotected. A daemon
    // whose control plane cannot connect is diagnosed from this line — there
    // is no refusal shape on the wire that could carry the reason instead.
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
    // The two `axum::serve` futures, each already told what to drain on. They
    // are built here rather than inline in the `select!` below because the
    // shutdown path has to await them *after* the select has returned: a
    // branch that owned its future would drop it the moment any other branch
    // resolved, and a dropped listener is every open connection reset.
    let ws_server = axum::serve(
        tcp,
        // Connect info here as well as on the HTTPS listener: `/ws` is routed
        // on both, and the handler needs the tunnel address a device arrives
        // on. An extractor a router cannot satisfy fails the request with a
        // 500 rather than at compile time, so a listener left out here is a
        // WebSocket that stops upgrading.
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().fired())
    .into_future();
    let ca_server = axum::serve(http_tcp, http_router)
        .with_graceful_shutdown(shutdown.clone().fired())
        .into_future();
    let stop = shutdown.clone();
    let handle = tokio::spawn(async move {
        // Pinned as locals so the `select!` can borrow them and the drain
        // below can still await them.
        tokio::pin!(ws_server, ca_server, https_server);
        let stopping = tokio::select! {
            r = &mut ws_server => { tracing::error!(?r, "ws server exited"); false },
            r = &mut ca_server => { tracing::error!(?r, "ca http server exited"); false },
            r = &mut https_server => { tracing::error!(?r, "https server exited"); false },
            () = crate::cplink::run_unix(cp_app, unix, cp_rx, cp_peer_check, crate::cplink::read_proc_cgroup) => { tracing::error!("cp link exited"); false },
            () = crate::dictation_link::run(dictation_store.clone(), dictation_listener, dictation_peer_check, crate::cplink::read_proc_cgroup) => { tracing::error!("dictation link exited"); false },
            // Bundled into the same select as everything else above so that
            // aborting `Served::handle` (what every test's teardown does)
            // stops this task too — a separately `tokio::spawn`ed loop would
            // outlive that abort and leak across tests. Never named a
            // fatal exit on its own: `cardlink::run` (or its no-updater
            // drain fallback) only returns if `updater_tx`'s every sender is
            // dropped, which happens when `app` itself is dropped — the same
            // shutdown condition the other branches answer to.
            () = crate::cardlink::run(updater_app, card_socket, updater_rx) => { tracing::error!("updater link exited"); false },
            // In the same select as everything else for `cardlink`'s reason:
            // aborting `Served::handle` has to stop this too, or a listener
            // and the descriptors it is holding outlive the daemon that was
            // asked to stop. A host with no preview socket configured parks
            // here forever, which is what "this branch is off" looks like to
            // a `select!`.
            () = serve_previews(preview_listener, previews) => { tracing::error!("preview handoff listener exited"); false },
            // In the same select as the rest for the reason `cardlink` and the
            // preview listener are: aborting `Served::handle` has to take this
            // listener with it, or a socket file and the task holding it
            // outlive the daemon a test just stopped.
            () = serve_admin(admin_app, admin_listener) => { tracing::error!("desk admin listener exited"); false },
            // The one branch that is not a failure. None of the four loops
            // above holds queued work — each is an accept loop or a redialler,
            // and dropping this task is all any of them needs — so what is
            // drained here is the three servers and the connections they
            // handed off.
            () = stop.clone().fired() => {
                tracing::info!("asked to stop; draining open connections");
                true
            },
        };
        dictation_store.shutdown();
        if !stopping {
            return;
        }
        // Asked through the handle because `axum_server` takes no shutdown
        // future; the two above were told when they were built.
        https_stop.graceful_shutdown(Some(DRAIN_DEADLINE));
        // A moment past `DRAIN_DEADLINE` rather than exactly it: the
        // `axum_server` half enforces the same bound from the inside, and two
        // timers set to the same instant decide by a coin toss which of them
        // reports. This one is the backstop under the other two, which have no
        // bound of their own — a `with_graceful_shutdown` waits for as long as
        // its connections take.
        let drained = tokio::time::timeout(DRAIN_DEADLINE + std::time::Duration::from_secs(1), async {
            let (ws, ca, https) = tokio::join!(ws_server, ca_server, https_server);
            for (which, result) in [("ws", ws), ("ca http", ca), ("https", https)] {
                if let Err(err) = result {
                    tracing::warn!(server = which, error = %err, "a listener ended in an error while stopping");
                }
            }
            // The listeners stop accepting long before the phones are gone:
            // hyper hands an upgraded socket to a task of its own and stops
            // counting it, so without this the process would exit with every
            // Close frame written into a buffer nobody flushed — which is the
            // reset this whole path exists to avoid.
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

/// The preview handoff listener, or a future that never finishes when there is
/// no socket to listen on.
///
/// A `select!` branch needs a future either way, and `pending()` is the honest
/// shape of "there is nothing here to serve": a branch that returned instead
/// would report the listener as having exited on every host that never had
/// one.
async fn serve_previews(
    listener: Option<tokio::net::UnixListener>,
    previews: crate::preview::TokenStore,
) {
    match listener {
        Some(listener) => crate::preview::serve(listener, previews).await,
        None => std::future::pending().await,
    }
}

/// The instructions the desk socket takes, one per connection: hang up on a
/// device, or run a pairing session.
///
/// Externally tagged, so `{"revoked": "<id>"}` reads exactly as it always has,
/// and `deny_unknown_fields` so a misspelt key is refused rather than silently
/// reading as an empty id: a request naming nobody would otherwise be answered
/// `ok` while closing nothing at all.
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

/// The legacy answer shape, as the one JSON value a line carries.
fn to_line(response: AdminResponse) -> serde_json::Value {
    serde_json::to_value(response).unwrap_or_default()
}

/// Carries out one desk request and composes its one-line answer.
async fn answer_admin(app: &App, req: AdminRequest) -> serde_json::Value {
    use crate::pairing_session::{ApproveOutcome, CloseOutcome};
    match req {
        AdminRequest::Revoked(device_id) => {
            // The identity is already out of the registry by the time the
            // desk gets here: this is the third step of the same order a
            // phone revoke runs, on its own, because the desk command is a
            // separate process with no other way into this daemon's
            // memory. Every connection watches the broadcast for itself,
            // so two connections held by one device are both closed; a
            // send with no receivers is a server nobody is connected to.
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
            // The registry lock is taken first and held across the session's
            // own, so the match, the enrolment and the request's consumption
            // are one step that neither a close nor another pairing can split.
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
                    // `address_noted: false` means the device is enrolled and
                    // its record has no tunnel address, so the desk prints the
                    // step that finishes it.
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

/// Enrols an approved request and records the tunnel address it came from, so
/// the device's record carries its address by the time the desk is told
/// `paired`. Called with the registry lock held.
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
    // Read back rather than trusted: `note_seen` declines some addresses
    // without an error, and what the desk needs to know is whether the record
    // now carries one.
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

/// What the desk is told back.
///
/// `ok` says the id was announced to every open connection, and nothing more
/// than that: a device with no connection open is announced to nobody, which
/// is the ordinary state of one. The desk command that dials this has already
/// taken the identity out of the registry by the time it gets here, so a
/// connection that never heard is one whose next handshake fails anyway.
#[derive(serde::Serialize)]
struct AdminResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// The request line's own cap.
///
/// Every real request is a few dozen bytes. The bound is here because
/// `read_until` into a `Vec` has no ceiling of its own: a connection that
/// sends no newline would otherwise grow this process — the one holding every
/// device's keys — for as long as it kept writing. Root-only reachable, so
/// this is availability rather than escalation, but the kernel's OOM killer
/// does not confine its choice of victim to whoever connected.
const ADMIN_MAX_REQUEST_BYTES: u64 = 4 * 1024;

/// The whole-connection deadline, bounding a caller that trickles bytes just
/// under any single read's own progress requirement — which neither a
/// per-read timeout nor [`ADMIN_MAX_REQUEST_BYTES`] alone catches.
const ADMIN_CONNECTION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Binds the desk socket **owner-only**, and the mode is the whole point.
///
/// `0600`, owned by this daemon's user, and deliberately *not* widened to
/// group `tunel-link` the way `cp.sock` and the preview socket are. Those two
/// are widened because another account has to reach them; this one is reached
/// only by a command run at the machine. The state directory that holds all
/// three is group-traversable by `tunel-link` on purpose — that is how a
/// resident reaches the updater's staging socket, which is the point of the
/// group — so a `0660 root:tunneld` socket here would be a socket a resident
/// can open, and one line on it (`{"revoked": <the operator's own device>}`)
/// would hang up every phone on the server. A non-root desk tool would need a
/// group residents are not in, and no such group exists yet.
///
/// The umask is forced for the bind itself rather than trusted: a unix socket
/// is created at `0777 & !umask`, which says nothing about who may connect,
/// and the narrowing chmod below only runs after the file already exists.
/// Under a permissive ambient umask that window is a world-writable socket.
/// The chmod still runs, because a mode applied only at creation is a mode
/// that depends on a caller having set something first.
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

/// Serves the desk socket, or parks for ever when there is none to serve.
///
/// The parking branch is [`serve_previews`]'s shape and exists for its reason:
/// a `select!` arm needs a future either way, and one that returned would
/// report the listener as having exited on every host where the bind failed.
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
        // One connection per task, so a caller that connects and then says
        // nothing cannot delay the next one past its own deadline.
        tokio::spawn(async move {
            if let Err(err) = handle_admin_connection(&app, stream).await {
                tracing::warn!(error = %err, "desk admin socket: a connection ended with an error");
            }
        });
    }
}

/// One JSON line in, one JSON line out, then the connection is done.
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
        // A clean close before anything arrived is not a request and is not
        // answered: `tunneld revoke` dials best-effort, and a probe that only
        // wanted to know whether anything is listening has its answer.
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

/// Group name shared with `install.sh`, which puts both `tunneld` and
/// `tunel-cp` in it. This is the one channel between the two otherwise
/// mutually-unreadable daemon accounts: `$PREFIX/state` is 0710 group
/// `tunel-link` (execute only, no read — traversal to a known path, not
/// listing), and this function grants the group access to the one file
/// under it the control plane actually needs to open.
const CP_LINK_GROUP: &str = "tunel-link";

/// Widens a just-bound socket to group `tunel-link` at 0660, so the
/// `tunel-cp` service user (a member of that group, per install.sh) can
/// connect without `$PREFIX/state` granting it anything else. A unix socket
/// inherits the process umask on creation, not a mode derived from anything
/// meaningful, and this daemon runs under `UMask=0077` — so without this call
/// the socket is 0600, has no group bits at all, and stays reachable only by
/// this daemon's own user.
///
/// `what` names the socket in the log lines, which are the only place an
/// operator learns that a channel they configured is unreachable.
///
/// Neither step is fatal on failure: a development checkout or a `DRY_RUN`
/// install has no `tunel-link` group (`getgrnam` returns nothing) and no
/// other account trying to reach this socket in the first place, so the
/// daemon logs and keeps running rather than refusing to start over a
/// cosmetic permission it doesn't need on a single-user box.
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
                // The group EXISTS, so this is an installed host that meant to
                // have this channel and does not: the socket stays owned by
                // this daemon alone and the control plane will crash-loop on
                // EACCES in a different journal, with nothing there naming the
                // cause. That is an unambiguously broken install, not the
                // benign development-box case below, so it is logged at error
                // with the remedy rather than left as a warning to scroll past.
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

/// `None` on a path that isn't representable as a C string (contains a NUL
/// byte) — not expected in practice since it comes from a config file, but
/// `CString::new` can fail and this call site cannot propagate a `Result`
/// without changing `serve`'s error path over a purely cosmetic step.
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

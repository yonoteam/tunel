use crate::app::App;
use serde::{Deserialize, Serialize};

/// The one Web Push origin iOS Safari uses. A subscription `endpoint` must be
/// exactly `https://web.push.apple.com/...`; anything else is refused so a
/// malicious (but enrolled) client can't turn the daemon's push sender into an
/// SSRF primitive against loopback, LAN, or cloud-metadata targets.
const APPLE_PUSH_HOST: &str = "web.push.apple.com";

/// Validate a push `endpoint` URL against the Apple Web Push allowlist. Rejects
/// non-HTTPS schemes, any host other than `web.push.apple.com` (so IP literals,
/// loopback, private/link-local addresses, and look-alike domains all fail the
/// exact-host check), embedded userinfo, and non-443 ports. Returns the reason
/// string on rejection.
pub fn validate_push_endpoint(endpoint: &str) -> Result<(), String> {
    let uri: axum::http::Uri = endpoint
        .parse()
        .map_err(|_| format!("unparseable endpoint {endpoint:?}"))?;
    if uri.scheme_str() != Some("https") {
        return Err(format!("endpoint scheme is not https: {endpoint:?}"));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| format!("endpoint has no authority: {endpoint:?}"))?;
    // `Authority` renders as `[userinfo@]host[:port]`; reject any userinfo.
    if authority.as_str().contains('@') {
        return Err(format!("endpoint carries userinfo: {endpoint:?}"));
    }
    match uri.host() {
        Some(h) if h == APPLE_PUSH_HOST => {}
        other => return Err(format!("endpoint host {other:?} is not {APPLE_PUSH_HOST}")),
    }
    if let Some(port) = uri.port_u16() {
        if port != 443 {
            return Err(format!("endpoint uses non-443 port {port}"));
        }
    }
    Ok(())
}

/// How many consecutive rejections make an endpoint the thing at fault rather
/// than the message. Low enough that a dead subscription stops costing a failed
/// send within a handful of notifications; high enough that a bug in this
/// daemon's own message building, which rejects *every* subscription alike,
/// does not wipe the host's subscriptions before anyone notices.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;

/// What a failed send says about the subscription it was sent to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushFailure {
    /// The service says this endpoint no longer exists (404 / 410). Defined by
    /// RFC 8030 to mean exactly that, so it is believed at once.
    Gone,
    /// The request was refused (400 and friends). This does *not* single out
    /// the subscription: the same answer comes back when this daemon builds a
    /// bad message, in which case every subscription fails together.
    Rejected,
    /// The service was unreachable, slow, or broken. Says nothing about the
    /// subscription at all.
    Transient,
}

impl PushFailure {
    /// Classifies a `web_push` error. Unknown variants are treated as
    /// transient: the safe direction is to keep a subscription that might be
    /// alive, not to discard one on a failure this code does not understand.
    pub fn classify(err: &web_push::WebPushError) -> Self {
        match err {
            web_push::WebPushError::EndpointNotFound | web_push::WebPushError::EndpointNotValid => {
                Self::Gone
            }
            web_push::WebPushError::BadRequest(_)
            | web_push::WebPushError::Unauthorized
            | web_push::WebPushError::InvalidUri
            | web_push::WebPushError::PayloadTooLarge => Self::Rejected,
            _ => Self::Transient,
        }
    }
}

/// Whether a subscription should be forgotten, given how its latest send failed
/// and how many consecutive rejections it has now accumulated.
pub fn should_drop_subscription(failure: PushFailure, consecutive: u32) -> bool {
    match failure {
        PushFailure::Gone => true,
        PushFailure::Rejected => consecutive >= MAX_CONSECUTIVE_FAILURES,
        PushFailure::Transient => false,
    }
}

/// Parse a browser push-subscription JSON blob and validate its `endpoint`.
pub fn validate_subscription(subscription_json: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(subscription_json)
        .map_err(|e| format!("bad subscription json: {e}"))?;
    let endpoint = v
        .get("endpoint")
        .and_then(|e| e.as_str())
        .ok_or_else(|| "subscription has no string endpoint".to_string())?;
    validate_push_endpoint(endpoint)
}

/// Build an RFC 8291 (aes128gcm) Web Push message, VAPID-signed, for `subscription_json`.
pub fn build_message(
    subscription_json: &str,
    vapid_pem: &[u8],
    payload: &[u8],
) -> anyhow::Result<web_push::WebPushMessage> {
    let sub: web_push::SubscriptionInfo = serde_json::from_str(subscription_json)?;
    let sig = web_push::VapidSignatureBuilder::from_pem(vapid_pem, &sub)?.build()?;
    let mut builder = web_push::WebPushMessageBuilder::new(&sub);
    builder.set_payload(web_push::ContentEncoding::Aes128Gcm, payload);
    builder.set_vapid_signature(sig);
    builder.set_ttl(60);
    Ok(builder.build()?)
}

/// Who a `Notify` is for: an explicit device, a session, or neither.
///
/// Kept as one named-field value instead of two positional `Option<String>`
/// parameters on purpose. `device_id` and `model_id` are the same type at
/// this boundary, and a call site that passed them positionally compiled
/// clean and passed the whole suite with the two swapped — nothing about
/// `Option<String>, Option<String>` says which is which. A caller now
/// builds a `NotifyScope { device_id, model_id }` by name (Rust's field-init
/// shorthand ties a local `device_id` to the field `device_id`), which does
/// not remove the possibility of a caller writing the fields
/// cross-assigned, but does remove the specific, easy-to-make-by-accident
/// mistake of two adjacent same-typed positional arguments getting
/// reordered in an edit.
#[derive(Debug, Clone, Default)]
pub struct NotifyScope {
    pub device_id: Option<String>,
    pub model_id: Option<String>,
}

/// Who a notification reaches, before anything is sent — pure enough to test
/// without a network.
///
/// `device_id` addresses one device directly (used for replies to that
/// device's own action) and wins outright: an explicit target is not
/// narrowed by opt-in. Otherwise a `model_id` narrows delivery to the devices
/// that asked about that session (`Registry::notify_targets`); with neither,
/// every device holding a subscription is a target — the server-wide case,
/// not subject to any session's opt-in.
pub fn targets_for(app: &App, scope: NotifyScope) -> Vec<(String, String)> {
    // Synchronous on purpose: `Registry` holds a cross-process lock for its
    // whole life, so this must not become an `async fn` with an `.await`
    // inside it — the lock would then be held across a suspension and every
    // other writer, in this process and out of it, would wait behind it.
    let reg = match crate::registry::Registry::load_or_create(&app.registry_path) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "notify: registry load failed");
            return Vec::new();
        }
    };
    match scope.device_id {
        Some(id) => reg
            .device(&id)
            .and_then(|d| {
                d.push_subscription
                    .clone()
                    .map(|s| (d.device_id.clone(), s))
            })
            .into_iter()
            .collect(),
        None => match scope.model_id {
            Some(m) => reg.notify_targets(&m),
            None => reg.push_targets(),
        },
    }
}

/// What a wake-up is about.
///
/// This is the whole vocabulary of a third protocol, and the smallest of the
/// three. The frame envelope and the trace body vocabulary both cross the
/// WireGuard link inside a Noise session; this one leaves by a different road
/// — RFC 8291 to Apple's push service — and is read by `pwa/src/sw.ts` in a
/// worker that holds none of the app's state and knows nothing else about the
/// wire. Until this type existed neither side named these words anywhere, so
/// the only statement of the protocol was that the sender and the reader
/// happened to spell the same three strings; a test on each side had been
/// carrying a fourth, `approval_pending`, that nothing sends.
///
/// **This enum is what this daemon names, not what it can be handed.** The
/// kind arrives as a free string over the internal link
/// ([`proto::link::CpToTun::Notify`]) and is minted in the control plane, a
/// separate binary that is deployed alongside this one but need not be the
/// same age. A word this daemon does not have is therefore a newer control
/// plane, and [`PushPayload::for_word`] forwards it: a wake-up withheld is a
/// phone silent about work it was asked to watch, which is a failure with no
/// symptom, and refusing an unrecognised word would buy nothing — the reader
/// treats an unknown kind as a wake-up too.
///
/// One coincidence is worth knowing before renaming anything. `resident_exited`
/// is spelled identically to a *frame* kind, and the control plane passes that
/// frame kind's own constant (`proto::payload::RESIDENT_EXITED`) as the push
/// kind. The two protocols are unrelated and share no definition, so renaming
/// the frame kind would silently rename this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushKind {
    /// A resident's harness ended.
    ResidentExited,
    /// A resident is blocked on the operator's answer.
    ApprovalRequested,
    /// The trace store would not take a record. About the server rather than
    /// any one session, so every subscribed device hears it.
    TraceStoreFailed,
    /// A deploy card is waiting for a slide and a PIN. Raised by this daemon
    /// itself (`cardlink`), not the control plane, since the card never passes
    /// through it. A card expires, and before this one was seen only if the
    /// app happened to be open.
    DeployRequested,
    /// A resident asked to run a command as root and the phone must answer.
    RootRequested,
}

impl PushKind {
    /// Every kind, so a test — and the cross-language check in
    /// `pwa/test/sw.test.ts`, which reads this file — has a list to walk
    /// rather than one to keep in step by hand.
    pub const ALL: [PushKind; 5] = [
        PushKind::ResidentExited,
        PushKind::ApprovalRequested,
        PushKind::TraceStoreFailed,
        PushKind::DeployRequested,
        PushKind::RootRequested,
    ];

    /// The word on the wire. Its own method rather than a `serde` derive over
    /// the variant names, for the reason the lifecycle marks and the refusal
    /// words have theirs: these are read by an installed copy of the app that
    /// may be older than this binary, and they must not move when a variant is
    /// renamed here.
    pub fn as_wire(self) -> &'static str {
        match self {
            PushKind::ResidentExited => "resident_exited",
            PushKind::ApprovalRequested => "approval_requested",
            PushKind::TraceStoreFailed => "trace_store_failed",
            PushKind::DeployRequested => "deploy_requested",
            PushKind::RootRequested => "root_requested",
        }
    }

    /// The kind a word names, or `None` for a word this binary does not have.
    pub fn from_wire(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_wire() == word)
    }
}

/// The whole payload of a wake-up: `{"kind": …}` and nothing else.
///
/// Deliberately one field, and this is the security property rather than
/// minimalism. The push service carries ciphertext, but the plaintext is
/// decrypted inside a service worker running on the app's own origin, where
/// this app's extractable private keys sit in IndexedDB — so the less a
/// wake-up is able to say, the less one can be made to say. It names what
/// happened and nothing about it; the phone opens the app to find out more.
/// Nothing a device or a resident wrote travels on this path.
///
/// `kind` is a `String` and not a [`PushKind`] because this type is the wire
/// and not the vocabulary: it has to be able to hold, and re-emit unchanged, a
/// word a newer control plane sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    pub kind: String,
}

impl PushPayload {
    /// The payload for a kind this daemon names.
    pub fn of(kind: PushKind) -> Self {
        Self {
            kind: kind.as_wire().to_string(),
        }
    }

    /// The payload for the word that arrived over the internal link, named
    /// here or not. See [`PushKind`] on why an unnamed word is carried rather
    /// than refused.
    pub fn for_word(word: &str) -> Self {
        Self {
            kind: word.to_string(),
        }
    }

    /// The bytes sent. The one place that says a construction of plain JSON
    /// data cannot fail, rather than an `expect` at the send site.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a push payload is plain JSON data")
    }

    /// Reads the bytes back, as the service worker's own parser does.
    ///
    /// `kind` is required and must be a string; unknown fields beside it are
    /// tolerated. That is the read path's rule — leniency about fields nobody
    /// asked for is what lets a protocol grow without a version bump, and a
    /// bump here is every installed copy of the app dead until it is
    /// force-closed — with `kind` required because it is the entire payload
    /// and a wake-up that does not say what it is about has nothing left to
    /// be. Nothing on this path is signed, so nothing on it is closed.
    ///
    /// Not on the send path: this daemon is the writer. It exists so that what
    /// is written can be shown to read back, and so the rule the worker
    /// follows is stated once in each language rather than only in the one
    /// that happens to run it.
    ///
    /// The object check is not ceremony. `serde`'s derived reader will fill a
    /// struct from a JSON *sequence* positionally, so `["resident_exited"]`
    /// parses as a payload here while the worker — which asks for a property
    /// named `kind` — sees nothing at all. A statement of the same rule in two
    /// languages that disagrees about what a payload even is would be the
    /// drift this type exists to remove, written into the fix.
    pub fn from_json(bytes: &str) -> Result<Self, serde_json::Error> {
        let value: serde_json::Value = serde_json::from_str(bytes)?;
        if !value.is_object() {
            return Err(<serde_json::Error as serde::de::Error>::custom(
                "a push payload is a JSON object",
            ));
        }
        serde_json::from_value(value)
    }
}

/// Best-effort wake-up. Any failure logs and drops — no state depends on delivery.
pub async fn dispatch(app: &App, scope: NotifyScope, kind: &str) {
    if PushKind::from_wire(kind).is_none() {
        // Sent anyway; see `PushKind`. Logged because the alternative to
        // refusing an unknown word is not noticing one, and the two binaries
        // drifting apart is exactly what this is worth a line about.
        tracing::warn!(
            kind,
            "notify: a push kind this daemon does not name; sending it unchanged"
        );
    }
    let payload = PushPayload::for_word(kind).to_json();
    let subs = targets_for(app, scope.clone());
    if subs.is_empty() {
        tracing::info!(
            device_id = ?scope.device_id,
            model_id = ?scope.model_id,
            kind,
            "notify: no push subscription; dropping"
        );
        return;
    }
    let client = match web_push::IsahcWebPushClient::new() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "notify: push client init failed");
            return;
        }
    };
    for (device, sub) in subs {
        // Defense in depth: even though endpoints are validated when stored,
        // re-check before sending so a hand-edited registry can't SSRF.
        if let Err(reason) = validate_subscription(&sub) {
            tracing::warn!(%reason, %device, "notify: refusing push to disallowed endpoint");
            continue;
        }
        let outcome = match build_message(&sub, &app.vapid_pem, payload.as_bytes()) {
            Ok(msg) => {
                use web_push::WebPushClient as _;
                match tokio::time::timeout(std::time::Duration::from_secs(10), client.send(msg))
                    .await
                {
                    Ok(Ok(())) => None,
                    Ok(Err(e)) => {
                        let failure = PushFailure::classify(&e);
                        // Named, because the log's silence on success meant a
                        // failure line beside an invisible delivery read as
                        // "push is broken" when one endpoint of two was dead.
                        tracing::warn!(error = %e, %device, ?failure, "notify: push send failed (dropped)");
                        Some(failure)
                    }
                    Err(_) => {
                        tracing::warn!(kind, %device, "notify: push send timed out (dropped)");
                        Some(PushFailure::Transient)
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, %device, "notify: build failed (dropped)");
                // Never the endpoint's fault: the message was not built, so
                // nothing was asked of the push service.
                Some(PushFailure::Transient)
            }
        };
        forget_if_dead(app, &device, outcome).await;
    }
}

/// Records one send's outcome against its device, and forgets the subscription
/// when the outcome says the endpoint is the thing at fault.
///
/// Best-effort like the rest of this path: a registry that cannot be written
/// leaves the subscription in place, which costs another failed send rather
/// than losing a device's ability to be woken.
async fn forget_if_dead(app: &App, device: &str, outcome: Option<PushFailure>) {
    // Nothing in this body awaits, which is what makes holding a `Registry`
    // here safe: it carries a cross-process lock on the registry file, and a
    // suspension inside its scope parks every other writer with it.
    let mut reg = match crate::registry::Registry::load_or_create(&app.registry_path) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "notify: registry load failed while recording outcome");
            return;
        }
    };
    let delivered = outcome.is_none();
    if let Err(e) = reg.note_push_outcome(device, delivered) {
        tracing::warn!(error = %e, %device, "notify: could not record push outcome");
        return;
    }
    let Some(failure) = outcome else { return };
    if should_drop_subscription(failure, reg.push_failures(device)) {
        match reg.clear_push_subscription(device) {
            Ok(()) => tracing::info!(
                %device,
                ?failure,
                "notify: forgetting a push subscription the service will not accept"
            ),
            Err(e) => tracing::warn!(error = %e, %device, "notify: could not forget subscription"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_push_endpoint, validate_subscription};

    #[test]
    fn accepts_only_the_apple_web_push_host() {
        assert!(validate_push_endpoint("https://web.push.apple.com/abc123").is_ok());
        assert!(validate_push_endpoint("https://web.push.apple.com:443/abc").is_ok());
    }

    #[test]
    fn rejects_every_ssrf_class() {
        for bad in [
            "http://web.push.apple.com/abc",             // non-https scheme
            "https://web.push.apple.com:8443/abc",       // unexpected port
            "https://127.0.0.1/abc",                     // loopback IP literal
            "https://169.254.169.254/latest/meta-data/", // cloud metadata
            "https://10.0.0.5/abc",                      // private LAN
            "https://[::1]/abc",                         // IPv6 loopback
            "https://evil.example.com/abc",              // wrong host
            "https://web.push.apple.com.evil.com/abc",   // suffix look-alike
            "https://user:pass@web.push.apple.com/abc",  // embedded userinfo
            "ftp://web.push.apple.com/abc",              // non-https scheme
            "not a url",                                 // unparseable
        ] {
            assert!(
                validate_push_endpoint(bad).is_err(),
                "should have rejected: {bad}"
            );
        }
    }

    #[test]
    fn subscription_json_endpoint_is_validated() {
        assert!(
            validate_subscription(r#"{"endpoint":"https://web.push.apple.com/x","keys":{}}"#)
                .is_ok()
        );
        assert!(validate_subscription(r#"{"endpoint":"http://127.0.0.1/x"}"#).is_err());
        assert!(validate_subscription(r#"{"endpoint":"x"}"#).is_err());
        assert!(validate_subscription(r#"{"no_endpoint":true}"#).is_err());
        assert!(validate_subscription("not json").is_err());
    }
}

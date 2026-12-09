use crate::app::App;
use serde::{Deserialize, Serialize};

/// The only allowed Web Push host is Apple's, preventing an enrolled client
/// using push delivery for SSRF to loopback, LAN or cloud metadata services.
const APPLE_PUSH_HOST: &str = "web.push.apple.com";

/// Validation requires HTTPS, the exact Apple host, no userinfo and the default
/// port or 443. Exact host matching excludes IP literals and look-alike
/// domains.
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
    // Reject userinfo in the authority, even with an allowed host.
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

/// The number of consecutive failed sends after which a rejected endpoint is
/// dropped. Allow several failures so a daemon message-building bug affecting
/// all subscriptions does not immediately remove them. Transient failures count
/// toward the total but never trigger removal themselves.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushFailure {
    /// HTTP 404 or 410 reports an absent endpoint under RFC 8030. Remove
    /// the subscription immediately.
    Gone,
    /// A request rejection can also indicate a malformed message from this
    /// daemon, affecting all subscriptions rather than one endpoint.
    Rejected,
    /// An unreachable, slow or failing service does not establish that the
    /// subscription is invalid.
    Transient,
}

impl PushFailure {
    /// The classifier preserves subscriptions on unknown errors by treating
    /// them as transient.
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

pub fn should_drop_subscription(failure: PushFailure, consecutive: u32) -> bool {
    match failure {
        PushFailure::Gone => true,
        PushFailure::Rejected => consecutive >= MAX_CONSECUTIVE_FAILURES,
        PushFailure::Transient => false,
    }
}

pub fn validate_subscription(subscription_json: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(subscription_json)
        .map_err(|e| format!("bad subscription json: {e}"))?;
    let endpoint = v
        .get("endpoint")
        .and_then(|e| e.as_str())
        .ok_or_else(|| "subscription has no string endpoint".to_string())?;
    validate_push_endpoint(endpoint)
}

/// The message uses RFC 8291 `aes128gcm` encryption and a VAPID signature.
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

/// Named fields distinguish same-typed device and model ids. Adjacent
/// positional `Option<String>` arguments can be swapped without a compiler
/// error. Named construction prevents accidental argument reordering, though
/// explicit cross-assignment remains possible.
#[derive(Debug, Clone, Default)]
pub struct NotifyScope {
    pub device_id: Option<String>,
    pub model_id: Option<String>,
}

/// An explicit device target overrides session opt-ins. Otherwise a
/// model id limits delivery to that session's subscribers. With neither,
/// notify every subscribed device for a server-wide event. Keep target
/// selection independent of network sends for testing.
pub fn targets_for(app: &App, scope: NotifyScope) -> Vec<(String, String)> {
    // Retaining the registry's file lock across an await would block all
    // other writers during suspension.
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

pub use proto::push::{NotifyKind, PushKind};

/// The event kind and optional resident name are end-to-end encrypted for
/// the subscribed device with RFC 8291. The worker decrypts them on the app
/// origin alongside extractable keys in IndexedDB. Their influence is
/// restricted to notification text. The phone opens the app for details.
///
/// Use a string to preserve unknown kind words from newer control
/// planes instead of rejecting them as unknown [`PushKind`] variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl PushPayload {
    pub fn of(kind: PushKind) -> Self {
        Self::for_word(kind.as_wire(), None)
    }

    /// The constructor preserves kind words absent from this build's
    /// vocabulary. See [`PushKind`] for the compatibility rule.
    pub fn for_word(word: &str, name: Option<&str>) -> Self {
        Self {
            kind: word.to_string(),
            name: name.map(str::to_owned),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a push payload is plain JSON data")
    }

    /// The parser matches the service worker's parser: it requires an object
    /// with a string `kind`, and tolerates unknown fields to allow protocol
    /// extensions without forcing installed apps to restart. This unsigned read
    /// path is tested for round-trip compatibility, not used to send messages.
    ///
    /// Check the object explicitly. Serde can otherwise deserialize a struct
    /// from a positional array such as `["resident_exited"]`, which the
    /// worker would reject because it reads a property named `kind`.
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

/// Delivery is best effort: log and drop failures. No state depends on it.
pub async fn dispatch(app: &App, scope: NotifyScope, kind: &NotifyKind, name: Option<&str>) {
    let kind = match kind {
        NotifyKind::Known(known) => known.as_wire(),
        NotifyKind::Unrecognised(word) => {
            // Preserve unknown words and log version skew between the control
            // plane and this daemon's push vocabulary.
            tracing::warn!(
                kind = word.as_str(),
                "notify: a push kind this daemon does not name; sending it unchanged"
            );
            word.as_str()
        }
    };
    let payload = PushPayload::for_word(kind, name).to_json();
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
        // Revalidate stored endpoints before sending so hand-edited registry
        // entries cannot enable SSRF.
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
                        // Include the device in failure logs so one dead endpoint can be
                        // distinguished from a failure affecting every subscription.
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
                // A build failure made no request to the push service and provides
                // no evidence that the endpoint is invalid.
                Some(PushFailure::Transient)
            }
        };
        forget_if_dead(app, &device, outcome).await;
    }
}

/// The function preserves a subscription if its outcome cannot be saved.
/// Another failed send is preferable to removing a working notification route.
async fn forget_if_dead(app: &App, device: &str, outcome: Option<PushFailure>) {
    // Do not add an await while the registry is in scope: its cross-process
    // file lock would block every writer during suspension.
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

//! One table of what each phone command is.
//!
//! Every frame kind a device may send has a [`CommandKind`], and
//! [`CommandKind::spec`] says, in one `match` with no catch-all arm, how it is
//! authenticated, whether its nonce may be empty, where it goes, how a direct
//! answer finds its asker, and which word a refusal of it is filed under. Both
//! daemons read their dispatch from here, so a command added to the enum and
//! not described here fails to compile rather than being dropped in one daemon
//! and handled in the other.
//!
//! Each [`Spec`] field exists because of the failure written on it. A field
//! that prevented nothing would be a field to keep in step for no reason, and
//! is not here.
//!
//! What this table does not decide, and must not: the order the boundary
//! checks a signed command in (verify, parse, re-kind, fresh, spend — see
//! [`crate::freshness::admit`]), the device (always the session's, never the
//! payload's), and the target (always from inside the signature).

use crate::action::SignedAction;
use crate::link::RefusedCommand;

/// A frame kind a device may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CommandKind {
    // Signed: the payload is verified against the device's key and read from
    // inside the signature.
    DictateBegin,
    Stop,
    ApprovalResponse,
    Launch,
    Resume,
    Forget,
    ForgetMany,
    CancelNative,
    DeployResponse,
    DeployEnroll,
    Preview,
    Compact,
    SetHarnessModel,
    RevokeDevice,
    UsageLimits,
    LaunchModels,
    OpenApp,
    RootResponse,
    // Session: authenticated by the Noise session the frame arrived on.
    Chat,
    Browse,
    Read,
    FoundTranscript,
    ResolvePaths,
    FinishedChildren,
    CloseApp,
    ListDevices,
    RenameDevice,
    Notify,
    DeployCommit,
}

/// The table's description of one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// Signed with which action word, or carried on the session alone.
    ///
    /// Prevents a signed kind being added to one daemon's list and not the
    /// other's, and a payload being accepted under another kind's word: the
    /// re-kinding check is [`CommandKind::accepts`], and that the words are
    /// injective is a test over [`CommandKind::ALL`] rather than a comment.
    pub auth: Auth,
    /// Which process carries the command out.
    ///
    /// Prevents a forwarded kind with no control-plane arm being verified,
    /// spent and dropped in silence, and a deploy, an enrolment, a root
    /// approval or a revoke ever reaching the control plane.
    pub route: Route,
    /// How a direct answer from the control plane finds the connection that
    /// asked, through `tunneld`'s answer routes. `None` for a command whose
    /// answer is published, that has none, or whose own route answers it
    /// (dictation routes its own answers by device and request id).
    ///
    /// Prevents a direct answer going to the device's newest connection
    /// because nobody added its kind to the answer routes, and an echoed nonce
    /// with no width bound making an answer too big to deliver
    /// ([`Spec::bounds_nonce_width`]).
    pub direct: Option<Direct>,
    /// The word a refusal of this command is filed under, when the boundary
    /// can refuse it.
    ///
    /// Prevents a refusal being filed under another command's word, which the
    /// phone would draw against the wrong request.
    pub refused_as: Option<RefusedCommand>,
}

/// How a command is authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// Signed by the device's key. `action` is the word the signed payload
    /// must carry for this kind.
    Signed {
        action: &'static str,
        /// Whether the payload may carry an empty nonce.
        ///
        /// Prevents the next signed kind inheriting the empty-nonce hole: an
        /// empty nonce spends nothing, so a kind that allowed one would be
        /// replayable for the whole freshness window. [`crate::freshness::admit`]
        /// refuses `Required` with an empty nonce even if the action's struct
        /// forgot to.
        nonce: NonceRule,
    },
    /// Carried on the authenticated session alone.
    Session,
}

/// Whether a signed command's nonce may be empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceRule {
    /// Must be non-empty, and is spent.
    Required,
    /// May be absent or empty, which spends nothing and so is not single-use.
    /// Only `preview`: it mints a URL for a file the same device can already
    /// `read`, and an app that signs no nonce must still be able to ask.
    Optional,
}

/// Which process carries a command out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Forwarded to the control plane.
    ControlPlane,
    /// Forwarded to the control plane as an app open, which `tunneld` relays.
    AppOpen,
    /// Forwarded to the control plane as an app close.
    AppClose,
    /// Answered by `tunneld` itself.
    Tunneld,
    /// Handed to the root updater, never to the control plane.
    Updater,
    /// Handed to the WireGuard helper, never to the control plane.
    WgHelper,
    /// Handed to the dictation service.
    Dictation,
}

/// How a direct answer finds the connection that asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direct {
    /// The answer echoes the request's nonce and is routed by it.
    ByNonce,
    /// The answer carries no nonce; it goes to every connection of the device
    /// waiting for a usage answer.
    ToUsageWaiters,
}

impl Spec {
    /// Whether the nonce of this command is refused when wider than
    /// [`crate::payload::MAX_NONCE_BYTES`] at the boundary: a session command
    /// whose answer echoes its nonce. A signed command's nonce is not
    /// width-checked at the boundary.
    pub const fn bounds_nonce_width(&self) -> bool {
        matches!(self.auth, Auth::Session) && matches!(self.direct, Some(Direct::ByNonce))
    }
}

/// Shorthand for the table: a signed kind whose nonce is required.
const fn required(action: &'static str) -> Auth {
    Auth::Signed {
        action,
        nonce: NonceRule::Required,
    }
}

impl CommandKind {
    /// Every kind. Pinned by `all_lists_every_kind_once` in `tests/command.rs`,
    /// whose match has no catch-all arm.
    pub const ALL: [CommandKind; 29] = [
        CommandKind::DictateBegin,
        CommandKind::Stop,
        CommandKind::ApprovalResponse,
        CommandKind::Launch,
        CommandKind::Resume,
        CommandKind::Forget,
        CommandKind::ForgetMany,
        CommandKind::CancelNative,
        CommandKind::DeployResponse,
        CommandKind::DeployEnroll,
        CommandKind::Preview,
        CommandKind::Compact,
        CommandKind::SetHarnessModel,
        CommandKind::RevokeDevice,
        CommandKind::UsageLimits,
        CommandKind::LaunchModels,
        CommandKind::OpenApp,
        CommandKind::RootResponse,
        CommandKind::Chat,
        CommandKind::Browse,
        CommandKind::Read,
        CommandKind::FoundTranscript,
        CommandKind::ResolvePaths,
        CommandKind::FinishedChildren,
        CommandKind::CloseApp,
        CommandKind::ListDevices,
        CommandKind::RenameDevice,
        CommandKind::Notify,
        CommandKind::DeployCommit,
    ];

    /// The kind a frame's `kind` names, or `None` for a word that is not a
    /// command (a `subscribe`, say, or nothing this server has).
    pub fn from_wire(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_wire() == word)
    }

    /// The frame kind on the wire.
    pub const fn as_wire(self) -> &'static str {
        match self {
            CommandKind::DictateBegin => "dictate_begin",
            CommandKind::Stop => "stop",
            CommandKind::ApprovalResponse => "approval_response",
            CommandKind::Launch => "launch",
            CommandKind::Resume => "resume",
            CommandKind::Forget => "forget",
            CommandKind::ForgetMany => "forget_many",
            CommandKind::CancelNative => "cancel_native",
            CommandKind::DeployResponse => crate::update::DEPLOY_RESPONSE,
            CommandKind::DeployEnroll => "deploy_enroll",
            CommandKind::Preview => "preview",
            CommandKind::Compact => "compact",
            CommandKind::SetHarnessModel => "set_harness_model",
            CommandKind::RevokeDevice => "revoke_device",
            CommandKind::UsageLimits => crate::payload::USAGE_LIMITS,
            CommandKind::LaunchModels => crate::payload::LAUNCH_MODELS,
            CommandKind::OpenApp => "open_app",
            CommandKind::RootResponse => "root_response",
            CommandKind::Chat => "chat",
            CommandKind::Browse => "browse",
            CommandKind::Read => "read",
            CommandKind::FoundTranscript => crate::payload::FOUND_TRANSCRIPT,
            CommandKind::ResolvePaths => crate::payload::RESOLVE_PATHS,
            CommandKind::FinishedChildren => crate::payload::FINISHED_CHILDREN,
            CommandKind::CloseApp => crate::payload::CLOSE_APP,
            CommandKind::ListDevices => "list_devices",
            CommandKind::RenameDevice => crate::payload::RENAME_DEVICE,
            CommandKind::Notify => "notify",
            CommandKind::DeployCommit => crate::update::DEPLOY_COMMIT,
        }
    }

    /// What this command is. A `match` with no catch-all arm, so a new kind
    /// is described here or does not compile.
    pub const fn spec(self) -> Spec {
        use CommandKind as K;
        use Direct::{ByNonce, ToUsageWaiters};
        use RefusedCommand as R;
        use Route::*;
        let (auth, route, direct, refused_as) = match self {
            K::DictateBegin => (
                required("dictate_begin"),
                Dictation,
                None,
                Some(R::DictateBegin),
            ),
            K::Stop => (required("stop"), ControlPlane, None, Some(R::Stop)),
            K::ApprovalResponse => (
                required("approval_response"),
                ControlPlane,
                None,
                Some(R::ApprovalResponse),
            ),
            K::Launch => (required("launch"), ControlPlane, None, Some(R::Launch)),
            K::Resume => (required("resume"), ControlPlane, None, Some(R::Resume)),
            K::Forget => (required("forget"), ControlPlane, None, Some(R::Forget)),
            K::ForgetMany => (
                required("forget_many"),
                ControlPlane,
                None,
                Some(R::ForgetMany),
            ),
            K::CancelNative => (
                required("cancel_native"),
                ControlPlane,
                None,
                Some(R::CancelNative),
            ),
            // The one kind whose action word is not its own: the frame kind is
            // fixed vocabulary on the `update` channel, and what the device
            // signs is a deploy.
            K::DeployResponse => (required("deploy"), Updater, None, Some(R::DeployResponse)),
            K::DeployEnroll => (
                required("deploy_enroll"),
                Updater,
                None,
                Some(R::DeployEnroll),
            ),
            K::Preview => (
                Auth::Signed {
                    action: "preview",
                    nonce: NonceRule::Optional,
                },
                ControlPlane,
                Some(ByNonce),
                Some(R::Preview),
            ),
            K::Compact => (required("compact"), ControlPlane, None, Some(R::Compact)),
            K::SetHarnessModel => (
                required("set_harness_model"),
                ControlPlane,
                None,
                Some(R::SetHarnessModel),
            ),
            K::RevokeDevice => (
                required("revoke_device"),
                WgHelper,
                None,
                Some(R::RevokeDevice),
            ),
            K::UsageLimits => (
                required("usage_limits"),
                ControlPlane,
                Some(ToUsageWaiters),
                Some(R::UsageLimits),
            ),
            K::LaunchModels => (
                required("launch_models"),
                ControlPlane,
                Some(ByNonce),
                Some(R::LaunchModels),
            ),
            K::OpenApp => (
                required("open_app"),
                AppOpen,
                Some(ByNonce),
                Some(R::OpenApp),
            ),
            K::RootResponse => (
                required("root_response"),
                Updater,
                None,
                Some(R::RootResponse),
            ),
            K::Chat => (Auth::Session, ControlPlane, None, Some(R::Chat)),
            K::Browse => (Auth::Session, ControlPlane, None, None),
            K::Read => (Auth::Session, ControlPlane, Some(ByNonce), None),
            K::FoundTranscript => (Auth::Session, ControlPlane, Some(ByNonce), None),
            K::ResolvePaths => (Auth::Session, ControlPlane, Some(ByNonce), None),
            K::FinishedChildren => (Auth::Session, ControlPlane, Some(ByNonce), None),
            K::CloseApp => (Auth::Session, AppClose, None, None),
            K::ListDevices => (Auth::Session, Tunneld, None, None),
            K::RenameDevice => (Auth::Session, Tunneld, None, None),
            K::Notify => (Auth::Session, Tunneld, None, Some(R::Notify)),
            K::DeployCommit => (Auth::Session, Updater, None, None),
        };
        Spec {
            auth,
            route,
            direct,
            refused_as,
        }
    }

    /// Whether a verified payload may be carried out under this kind: its
    /// action word is this kind's. Never true for a session kind, which has no
    /// signed payload to accept.
    ///
    /// This is the re-kinding check. A payload signed for one action must not
    /// run as another, and the table's words are injective, so a payload is
    /// accepted under exactly one kind.
    pub fn accepts(self, action: &SignedAction) -> bool {
        match self.spec().auth {
            Auth::Signed { action: word, .. } => action.name() == word,
            Auth::Session => false,
        }
    }
}

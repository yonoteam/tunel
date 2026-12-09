//! Both daemons dispatch device commands from this table.
//!
//! Each [`CommandKind`] has an exhaustive [`CommandKind::spec`] entry naming
//! its authentication, nonce rule, destination, direct-answer route, and refusal
//! word. Adding a variant without a specification fails compilation instead of
//! silently omitting dispatch in one daemon.
//!
//! The fields on [`Spec`] document the failure each prevents. The table does
//! not set the boundary check order: verify, parse, check the action word,
//! check freshness, then spend the nonce (see [`crate::freshness::admit`]).
//! The requester is always the session's device. Signed targets always come
//! from inside the signature.

use crate::action::SignedAction;
use crate::link::RefusedCommand;

/// A frame kind a device may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CommandKind {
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
    DeployDecline,
    WriteFile,
    Diagnostics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// Both daemons use this authentication rule so their signed-kind sets
    /// cannot differ. The signed action word is checked by [`CommandKind::accepts`]
    /// to prevent execution as another kind. Tests over [`CommandKind::ALL`]
    /// require distinct words for signed kinds.
    pub auth: Auth,
    /// A forwarded kind must have a control-plane handler or receive a refusal.
    /// Deploys, enrollments, root approvals, and revokes must bypass the control
    /// plane rather than being verified, spent, and silently dropped there.
    pub route: Route,
    /// Route direct control-plane answers to the requesting connection through
    /// `tunneld`, rather than the device's newest connection. Published answers,
    /// commands without answers, and commands with their own answer routing use
    /// `None`. Dictation routes by device and request id.
    ///
    /// Session commands that echo nonces also require a width bound to keep
    /// answers deliverable. See [`Spec::bounds_nonce_width`].
    pub direct: Option<Direct>,
    /// The phone uses this refusal command word to associate a boundary refusal
    /// with the correct request.
    pub refused_as: Option<RefusedCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// Verify with the device's key and require this signed action word.
    Signed {
        action: &'static str,
        /// Enforce this rule in [`crate::freshness::admit`] even if an action
        /// struct omits its empty-nonce check. Allowing an empty nonce would
        /// permit replay throughout the freshness window.
        nonce: NonceRule,
    },
    /// Authenticated by the Noise session without a command signature.
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceRule {
    /// A nonempty nonce is required and recorded for single use.
    Required,
    /// Absent or empty nonces provide no single-use protection. Only `preview`
    /// uses this rule: it mints a file URL for a device that can already `read`
    /// that file, and clients that omit the nonce must remain compatible.
    /// A supplied nonce correlates the preview answer.
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    ControlPlane,
    /// The control plane opens the app, and `tunneld` relays its port.
    AppOpen,
    /// Forward app closes to the control plane.
    AppClose,
    Tunneld,
    /// Send only to the root updater, bypassing the control plane.
    Updater,
    /// Send only to the WireGuard helper, bypassing the control plane.
    WgHelper,
    Dictation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direct {
    /// Correlate the requesting connection by the echoed nonce.
    ByNonce,
    /// With no nonce, send to every connection of the device waiting for a
    /// usage answer.
    ToUsageWaiters,
}

impl Spec {
    /// The result indicates whether session-command nonces echoed in answers need
    /// a bound of [`crate::payload::MAX_NONCE_BYTES`] to keep those answers
    /// deliverable.
    /// Signed-command nonces are not width-checked at this boundary.
    pub const fn bounds_nonce_width(&self) -> bool {
        matches!(self.auth, Auth::Session) && matches!(self.direct, Some(Direct::ByNonce))
    }
}

const fn required(action: &'static str) -> Auth {
    Auth::Signed {
        action,
        nonce: NonceRule::Required,
    }
}

impl CommandKind {
    /// An exhaustive match in `all_lists_every_kind_once` (`tests/command.rs`)
    /// checks that this list contains each kind once.
    pub const ALL: [CommandKind; 32] = [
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
        CommandKind::DeployDecline,
        CommandKind::WriteFile,
        CommandKind::Diagnostics,
    ];

    /// Non-command words such as `subscribe`, and unknown words, return `None`.
    pub fn from_wire(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_wire() == word)
    }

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
            CommandKind::DeployDecline => "deploy_decline",
            CommandKind::WriteFile => crate::payload::WRITE_FILE,
            CommandKind::Diagnostics => "diagnostics",
        }
    }

    /// The exhaustive match requires a specification for each new kind.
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
            // This is the only kind whose signed action word differs from its
            // frame kind: `deploy` rather than `deploy_response` on `update`.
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
            K::DeployDecline => (Auth::Session, Updater, None, None),
            K::Diagnostics => (Auth::Session, ControlPlane, None, None),
            K::WriteFile => (
                required("write_file"),
                ControlPlane,
                Some(ByNonce),
                Some(R::WriteFile),
            ),
        };
        Spec {
            auth,
            route,
            direct,
            refused_as,
        }
    }

    /// Signed action words
    /// are distinct, so a payload matches exactly one kind.
    pub fn accepts(self, action: &SignedAction) -> bool {
        match self.spec().auth {
            Auth::Signed { action: word, .. } => action.name() == word,
            Auth::Session => false,
        }
    }
}

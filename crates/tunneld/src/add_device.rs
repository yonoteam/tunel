//! `tunneld add-device`: one command at the computer that walks the operator
//! through adding a device, step by step.
//!
//! The computer cannot see the WireGuard app being installed, the certificate
//! being trusted, or the app being added to the Home Screen. It can see three
//! things, and this command waits on each of them: a handshake from the exact
//! peer it created, a pairing approved by the code the operator types, and a
//! deploy-key candidate whose fingerprint the operator types.
//!
//! **Nothing is left half set up before pairing.** A stop, an error or a
//! refusal before the device is paired first closes the pairing session (so
//! an approval cannot land after the decision to cancel), then removes the
//! peer this run created, by the exact public key it generated and never by
//! address, from the live interface and from `wg0.conf`. If that removal
//! fails, the command that finishes it is printed. After pairing the tunnel is
//! kept: the device works, and the deploy key can be set up later with
//! `--key-only`.
//!
//! The flow is written against two traits so that it can be tested whole:
//! [`Prompt`] is the terminal and [`Host`] is everything the command touches.
//! [`TerminalPrompt`] and [`DeskHost`] are the real ones.

use anyhow::Context;
use std::time::Duration;

/// How often the handshake is asked about while waiting for the device to
/// connect.
pub const HANDSHAKE_POLL: Duration = Duration::from_secs(2);

/// How long the handshake is waited for before the operator is asked whether
/// to keep waiting. Installing an app and scanning a code takes minutes.
pub const HANDSHAKE_WAIT: Duration = Duration::from_secs(180);

/// How often the device's record is read while waiting for its address.
pub const ADDRESS_POLL: Duration = Duration::from_secs(2);

/// How long a paired device's address is waited for. The address is stamped
/// on the device's next connection, which an open app makes within moments.
pub const ADDRESS_WAIT: Duration = Duration::from_secs(120);

/// How long the pairing session stays open at the daemon. Bounds how long a
/// code typed here can mean anything, and is far longer than typing one takes.
pub const PAIRING_TTL: Duration = Duration::from_secs(15 * 60);

/// The ceiling on any one command this runs (`wg show`, `tunel-updated`).
pub const COMMAND_DEADLINE: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// The words. Each is a row of the approved wording table, broken into lines
// at its title, its sentences and its numbered actions, never reworded.
// ---------------------------------------------------------------------------

pub const G0: &str = "Add a device to Tunel. This takes about five minutes. Press Ctrl-C at any time to stop. Nothing is left half set up.";
pub const G1: &str = "Step 1 of 6. Name.\nWhat should this device be called? (for example iPad)";
pub const G2_BEFORE_QR: &str = "Step 2 of 6. WireGuard.\n\
WireGuard is a VPN app. It gives this device a private, encrypted connection to this computer.\n\
1. Install WireGuard from the App Store.\n\
2. Open it and tap +.\n\
3. Choose Create from QR code and scan the code below.\n\
4. Name the tunnel Tunel and allow the VPN.\n\
5. Turn the tunnel on.";
pub const G2_AFTER_QR: &str = "Waiting for the device to connect…";
pub const G2B: &str = "Connected.";
/// The spec's own sentence for the end of a bounded handshake wait.
pub const KEEP_WAITING: &str = "Press Enter to keep waiting, or Ctrl-C to stop.";
pub const G5: &str = "Step 5 of 6. Pairing.\nType the code shown in your device's Tunel app:";
pub const G5_ASK: &str = "Type the code shown in your device's Tunel app:";
pub const G6: &str = "Step 6 of 6. Deploy key.\n\
A deploy key approves Tunel updates from the device.\n\
Set one up now? (yes/no)";
pub const G6_ASK: &str = "Set one up now? (yes/no)";
/// Said once, after a yes, so the operator knows where the fingerprint comes from.
pub const G6A: &str = "On the device, open Settings and tap Set up deploy key.";
pub const G6B: &str = "Type the fingerprint shown on the device:";
pub const G6C: &str = "Trusted.";
pub const G6D: &str =
    "No key with that fingerprint has arrived. Check the device and type it again.";
pub const G8: &str = "Stopped. The WireGuard entry for this device was removed.";
/// G8's first sentence alone: a stop when there is no WireGuard entry to
/// speak of, before step 2 made one or after pairing kept it.
pub const STOPPED: &str = "Stopped.";
pub const G9: &str = "Pairing could not start. Run sudo tunneld add-device again.";
/// G9 in place, after the last wrong code: the session ran out of tries.
pub const G9B: &str = "No tries left. Run sudo tunneld add-device again.";
pub const G10: &str = "Open Tunel on the device once more to finish.";
/// The rename screen's two refusals, reused for the name typed here.
pub const NAME_EMPTY: &str = "Enter a name.";
pub const NAME_TOO_LONG: &str = "Use at most 32 characters.";

pub fn g3(ca_url: &str) -> String {
    format!(
        "Step 3 of 6. Certificate.\n\
         The certificate is a small non-executable info-file. Installing it lets Safari trust this computer's private address.\n\
         1. In Safari, open {ca_url} and allow the download.\n\
         2. Open Settings, tap Profile Downloaded, then Install.\n\
         3. In Settings, open General, About, Certificate Trust Settings, and turn on full trust for tunel local CA.\n\
         Press Enter when done."
    )
}

pub fn g4(app_url: &str) -> String {
    format!(
        "Step 4 of 6. App.\n\
         1. In Safari, open {app_url}.\n\
         2. Tap Share, then Add to Home Screen, then Add.\n\
         3. Open Tunel from the Home Screen.\n\
         Press Enter when done."
    )
}

pub fn g5b(name: &str) -> String {
    format!("Paired as {name}.")
}

pub fn g5c(tries_left: u64) -> String {
    let tries = if tries_left == 1 { "try" } else { "tries" };
    format!("That code does not match. {tries_left} {tries} left.")
}

pub fn g7(name: &str, deploy_key: bool) -> String {
    if deploy_key {
        format!("Done. {name} is added, with a deploy key.")
    } else {
        format!("Done. {name} is added.")
    }
}

/// The terminal QR of `text`, as `wg-enroll` has always drawn it.
pub fn qr(text: &str) -> anyhow::Result<String> {
    let code = qrcode::QrCode::new(text.as_bytes())?;
    Ok(code
        .render::<qrcode::render::unicode::Dense1x2>()
        .quiet_zone(true)
        .build())
}

// ---------------------------------------------------------------------------
// The two seams.
// ---------------------------------------------------------------------------

/// What one read from the terminal produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Line(String),
    /// Ctrl-C, or the end of input: either way nobody will answer.
    Stop,
}

/// The terminal.
pub trait Prompt {
    fn say(&mut self, text: &str);
    fn ask(&mut self) -> Input;
    /// Waits `interval`, or less if the operator stops. `false` means stopped.
    fn pause(&mut self, interval: Duration) -> bool;
}

/// A peer this run added.
#[derive(Debug, Clone)]
pub struct NewPeer {
    pub public_key: String,
    pub address: String,
    pub client_config: String,
}

/// What `tunel-updated` answered, in its own words when it refused.
pub type UpdaterAnswer<T> = Result<T, String>;

/// Everything the command touches.
pub trait Host {
    /// Where the phone downloads the certificate.
    fn ca_url(&self) -> String;
    /// The app's address.
    fn app_url(&self) -> String;
    fn add_peer(&self, label: &str) -> anyhow::Result<NewPeer>;
    /// Removes exactly this key, from the interface and from the config.
    fn remove_peer(&self, public_key: &str) -> anyhow::Result<()>;
    /// The command that finishes a removal that failed.
    fn finishing_command(&self, public_key: &str) -> String;
    /// The latest handshake for this key, in seconds since the epoch; 0 is
    /// none yet.
    fn latest_handshake(&self, public_key: &str) -> anyhow::Result<u64>;
    /// One request to the daemon's `admin.sock`, one answer.
    fn admin(&self, request: &serde_json::Value) -> anyhow::Result<serde_json::Value>;
    /// The tunnel address the device's record carries, if any.
    fn device_address(&self, device_id: &str) -> anyhow::Result<Option<String>>;
    /// `tunel-updated list`'s output.
    fn updater_list(&self) -> UpdaterAnswer<String>;
    /// `tunel-updated trust <fingerprint>`.
    fn updater_trust(&self, fingerprint: &str) -> UpdaterAnswer<()>;
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// G7 was printed.
    Done { deploy_key: bool },
    /// `--key-only`: G6c was printed.
    KeyTrusted,
    /// `--key-only`: the operator answered no.
    KeyDeclined,
    /// The updater did not answer; its words were printed.
    UpdaterUnavailable,
    /// Stopped before pairing, and the peer was removed (G8).
    Stopped,
    /// Stopped before pairing, and removing the peer failed; the finishing
    /// command was printed.
    RemovalFailed,
    /// Pairing was refused (G9), and the peer was removed.
    PairingRefused,
    /// An approval may have landed and could not be ruled out, so the peer
    /// was left in place and the command that removes it was printed.
    PeerKept,
    /// Paired, and stopped after; the tunnel is kept.
    StoppedAfterPairing,
    /// Paired, and the record never gained an address (G10 twice).
    AddressMissing,
    /// Something failed before a peer existed; nothing to undo.
    Failed,
}

impl Outcome {
    /// Whether the process exits zero.
    pub fn success(self) -> bool {
        matches!(
            self,
            Outcome::Done { .. } | Outcome::KeyTrusted | Outcome::KeyDeclined
        )
    }
}

// ---------------------------------------------------------------------------
// The flow.
// ---------------------------------------------------------------------------

/// The whole walkthrough, steps 1 to 6.
pub fn run(io: &mut dyn Prompt, env: &dyn Host) -> Outcome {
    io.say(G0);

    // Step 1.
    io.say(G1);
    let Some(name) = ask_name(io) else {
        io.say(STOPPED);
        return Outcome::Stopped;
    };

    // Step 2.
    let peer = match env.add_peer(&name) {
        Ok(peer) => peer,
        Err(err) => {
            io.say(&format!("{err:#}"));
            return Outcome::Failed;
        }
    };
    let code = match qr(&peer.client_config) {
        Ok(code) => code,
        Err(err) => {
            io.say(&format!("{err:#}"));
            return undo(io, env, &peer, None, false, Outcome::Stopped).outcome();
        }
    };
    io.say(G2_BEFORE_QR);
    io.say(&code);
    io.say(G2_AFTER_QR);
    if wait_for_handshake(io, env, &peer) {
        io.say(G2B);
    } else {
        return undo(io, env, &peer, None, false, Outcome::Stopped).outcome();
    }

    // Steps 3 and 4. Nothing is typed between "Connected." and step 3, so
    // the blank line the Enter would have left is said here.
    io.say("");
    io.say(&g3(&env.ca_url()));
    if !enter(io) {
        return undo(io, env, &peer, None, false, Outcome::Stopped).outcome();
    }
    io.say(&g4(&env.app_url()));
    if !enter(io) {
        return undo(io, env, &peer, None, false, Outcome::Stopped).outcome();
    }

    // Step 5.
    let device_id = match pair(io, env, &peer, &name) {
        Undone::Paired(device_id) => device_id,
        Undone::Ended(outcome) => return outcome,
    };
    io.say(&g5b(&name));
    match wait_for_address(io, env, &device_id) {
        Address::Present => {}
        Address::Missing => return Outcome::AddressMissing,
        Address::Stopped => {
            io.say(STOPPED);
            return Outcome::StoppedAfterPairing;
        }
    }

    // Step 6. The operator's Enter after each earlier answer leaves a blank
    // line on the terminal; nothing is typed between the address wait and
    // this step, so the line is said here.
    io.say("");
    match deploy_key(io, env) {
        Key::Trusted => {
            io.say(&g7(&name, true));
            Outcome::Done { deploy_key: true }
        }
        Key::Declined | Key::Unavailable => {
            io.say(&g7(&name, false));
            Outcome::Done { deploy_key: false }
        }
        Key::Stopped => {
            io.say(STOPPED);
            Outcome::StoppedAfterPairing
        }
    }
}

/// `--key-only`: step 6 alone, for a device already paired.
pub fn run_key_only(io: &mut dyn Prompt, env: &dyn Host) -> Outcome {
    match deploy_key(io, env) {
        Key::Trusted => Outcome::KeyTrusted,
        Key::Declined => Outcome::KeyDeclined,
        Key::Unavailable => Outcome::UpdaterUnavailable,
        Key::Stopped => {
            io.say(STOPPED);
            Outcome::StoppedAfterPairing
        }
    }
}

/// A name the registry will take: trimmed, not blank, at most
/// `DEVICE_NAME_MAX` characters. Asked again until it is one.
fn ask_name(io: &mut dyn Prompt) -> Option<String> {
    loop {
        let Input::Line(line) = io.ask() else {
            return None;
        };
        let name = line.trim();
        if name.is_empty() {
            io.say(NAME_EMPTY);
        } else if name.chars().count() > proto::payload::DEVICE_NAME_MAX {
            io.say(NAME_TOO_LONG);
        } else {
            return Some(name.to_string());
        }
    }
}

fn enter(io: &mut dyn Prompt) -> bool {
    matches!(io.ask(), Input::Line(_))
}

/// `Ok(true)` once the peer has shaken hands, `Ok(false)` if the operator
/// stopped. A bounded wait, then the operator says whether to wait again.
fn wait_for_handshake(io: &mut dyn Prompt, env: &dyn Host, peer: &NewPeer) -> bool {
    let polls = (HANDSHAKE_WAIT.as_millis() / HANDSHAKE_POLL.as_millis()).max(1);
    loop {
        for _ in 0..polls {
            if shook_hands(env, peer) {
                return true;
            }
            if !io.pause(HANDSHAKE_POLL) {
                return false;
            }
        }
        if shook_hands(env, peer) {
            return true;
        }
        io.say(KEEP_WAITING);
        if !enter(io) {
            return false;
        }
    }
}

/// One look at the handshake. A `wg show` that fails is "not yet", not the
/// end of the step: the wait is bounded anyway, and one failed poll among
/// many should not take down a tunnel the device is about to bring up.
fn shook_hands(env: &dyn Host, peer: &NewPeer) -> bool {
    match env.latest_handshake(&peer.public_key) {
        Ok(at) => at > 0,
        Err(err) => {
            eprintln!("{err:#}");
            false
        }
    }
}

/// The code typed at the terminal: what the phone shows, with the space it
/// shows between the two halves taken out.
fn typed_code(line: &str) -> String {
    line.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Either the device is paired, or the run has ended with this outcome.
enum Undone {
    Paired(String),
    Ended(Outcome),
}

impl Undone {
    /// A stop that turned out to have been paired already still ends the run
    /// at the caller: the steps before pairing have nothing to go on with.
    fn outcome(self) -> Outcome {
        match self {
            Undone::Paired(_) => Outcome::StoppedAfterPairing,
            Undone::Ended(outcome) => outcome,
        }
    }
}

/// Step 5: open the session, read codes, approve.
fn pair(io: &mut dyn Prompt, env: &dyn Host, peer: &NewPeer, name: &str) -> Undone {
    let opened = env.admin(&serde_json::json!({
        "open_pairing": {
            "peer_ip": peer.address,
            "name": name,
            "ttl_ms": PAIRING_TTL.as_millis() as u64,
        }
    }));
    let session = match opened {
        Ok(answer) => match answer.get("session").and_then(|s| s.as_str()) {
            Some(session) => session.to_string(),
            None => {
                io.say(G9);
                return undo(io, env, peer, None, false, Outcome::PairingRefused);
            }
        },
        Err(err) => {
            eprintln!("{err:#}");
            io.say(G9);
            return undo(io, env, peer, None, false, Outcome::PairingRefused);
        }
    };

    io.say(G5);
    loop {
        let code = match io.ask() {
            Input::Line(line) => typed_code(&line),
            Input::Stop => return undo(io, env, peer, Some(&session), false, Outcome::Stopped),
        };
        if code.is_empty() {
            io.say(G5_ASK);
            continue;
        }
        let answer = env.admin(&serde_json::json!({
            "approve_pairing": { "session": session, "code": code }
        }));
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => {
                // The request may have reached the daemon and paired the
                // device before the answer was lost.
                eprintln!("{err:#}");
                io.say(G9);
                return undo(io, env, peer, Some(&session), true, Outcome::PairingRefused);
            }
        };
        if let Some(device_id) = answer.get("paired").and_then(|d| d.as_str()) {
            return Undone::Paired(device_id.to_string());
        }
        let refused = answer.get("refused").and_then(|r| r.as_str());
        let tries_left = answer.get("tries_left").and_then(|t| t.as_u64());
        match (refused, tries_left) {
            (Some("wrong_code"), Some(left)) if left > 0 => {
                io.say(&g5c(left));
                io.say(G5_ASK);
            }
            // The phone has not submitted its request yet (it retries with a
            // new code until the session is open). Nothing was spent.
            (Some("no_request"), _) => io.say(G5_ASK),
            // The last try was spent and the daemon closed the session.
            (Some("wrong_code"), Some(0)) => {
                io.say(G9B);
                return undo(
                    io,
                    env,
                    peer,
                    Some(&session),
                    false,
                    Outcome::PairingRefused,
                );
            }
            // `no_session` lands here too: the session expired, was used or
            // ran out of tries, so asking again can never succeed.
            _ => {
                io.say(G9);
                return undo(
                    io,
                    env,
                    peer,
                    Some(&session),
                    false,
                    Outcome::PairingRefused,
                );
            }
        }
    }
}

/// Undoes this run's peer: closes the session first, so an approval cannot
/// land after this decision, then removes the peer by its exact key.
///
/// A close that answers `already_paired` means an approval won the race: the
/// device is enrolled, so its tunnel is kept, and with the device's id the
/// caller goes on as paired.
///
/// `approval_in_doubt` is an approve request whose answer never came. It may
/// have paired the device. Unless the close then positively says
/// `cancelled`, the peer is left in place and the command that removes it is
/// printed: removing the tunnel of a device that did pair would leave it
/// enrolled and unreachable, with nothing to say so.
fn undo(
    io: &mut dyn Prompt,
    env: &dyn Host,
    peer: &NewPeer,
    session: Option<&str>,
    approval_in_doubt: bool,
    ended: Outcome,
) -> Undone {
    if let Some(session) = session {
        let closed = env.admin(&serde_json::json!({ "close_pairing": { "session": session } }));
        let word = match &closed {
            Ok(answer) => answer.get("closed").and_then(|c| c.as_str()),
            Err(err) => {
                eprintln!("{err:#}");
                None
            }
        };
        match word {
            Some("already_paired") => {
                let device_id = closed
                    .as_ref()
                    .ok()
                    .and_then(|a| a.get("device_id"))
                    .and_then(|d| d.as_str());
                return match device_id {
                    Some(device_id) => Undone::Paired(device_id.to_string()),
                    None => {
                        io.say(STOPPED);
                        Undone::Ended(Outcome::StoppedAfterPairing)
                    }
                };
            }
            Some("cancelled") => {}
            // Unconfirmed. Without an approve in doubt, nothing can have
            // paired: the only approvals are the ones this run asked for, and
            // each of those was answered.
            _ if approval_in_doubt => {
                io.say(&env.finishing_command(&peer.public_key));
                return Undone::Ended(Outcome::PeerKept);
            }
            _ => {}
        }
    }
    match env.remove_peer(&peer.public_key) {
        Ok(()) => {
            io.say(G8);
            Undone::Ended(ended)
        }
        Err(err) => {
            io.say(&format!("{err:#}"));
            io.say(&env.finishing_command(&peer.public_key));
            Undone::Ended(Outcome::RemovalFailed)
        }
    }
}

enum Address {
    Present,
    Missing,
    Stopped,
}

/// Completion waits for the device's record to carry its tunnel address,
/// because the slider that removes a device from a phone needs it. The
/// address is stamped on the device's next connection.
fn wait_for_address(io: &mut dyn Prompt, env: &dyn Host, device_id: &str) -> Address {
    let present = |env: &dyn Host| matches!(env.device_address(device_id), Ok(Some(_)));
    if present(env) {
        return Address::Present;
    }
    io.say(G10);
    let polls = (ADDRESS_WAIT.as_millis() / ADDRESS_POLL.as_millis()).max(1);
    for _ in 0..polls {
        if !io.pause(ADDRESS_POLL) {
            return Address::Stopped;
        }
        if present(env) {
            return Address::Present;
        }
    }
    io.say(G10);
    Address::Missing
}

enum Key {
    Trusted,
    Declined,
    Unavailable,
    Stopped,
}

/// The fingerprints `tunel-updated list` prints under its candidates heading.
pub fn listed_candidates(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in list.lines() {
        if line.starts_with("candidates awaiting") {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        let Some(entry) = line.strip_prefix("  ") else {
            break;
        };
        let entry = entry.trim();
        if entry.len() == 8 && entry.chars().all(|c| c.is_ascii_hexdigit()) {
            out.push(entry.to_string());
        }
    }
    out
}

/// Step 6: the deploy key, trusted only by the fingerprint the operator types.
fn deploy_key(io: &mut dyn Prompt, env: &dyn Host) -> Key {
    if let Err(words) = env.updater_list() {
        io.say(&words);
        return Key::Unavailable;
    }
    io.say(G6);
    loop {
        let Input::Line(line) = io.ask() else {
            return Key::Stopped;
        };
        match line.trim().to_ascii_lowercase().as_str() {
            "yes" | "y" => break,
            "no" | "n" => return Key::Declined,
            _ => io.say(G6_ASK),
        }
    }
    io.say(G6A);
    io.say(G6B);
    loop {
        let Input::Line(line) = io.ask() else {
            return Key::Stopped;
        };
        let typed = line.trim().to_ascii_lowercase();
        if typed.is_empty() {
            io.say(G6B);
            continue;
        }
        // Arrival order identifies nothing: a candidate is trusted only when
        // one with exactly the typed fingerprint is waiting.
        match env.updater_list() {
            Ok(list) if listed_candidates(&list).contains(&typed) => {}
            Ok(_) => {
                io.say(G6D);
                continue;
            }
            Err(words) => {
                io.say(&words);
                io.say(G6B);
                continue;
            }
        }
        match env.updater_trust(&typed) {
            Ok(()) => {
                io.say(G6C);
                return Key::Trusted;
            }
            Err(words) => {
                io.say(&words);
                io.say(G6B);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The real host.
// ---------------------------------------------------------------------------

/// The machine this runs on, as root.
pub struct DeskHost {
    pub cfg: crate::config::Config,
    pub config_path: std::path::PathBuf,
    pub wg_conf: std::path::PathBuf,
    pub wg_command: String,
    pub updated_command: String,
}

impl DeskHost {
    fn paths(&self) -> tunel_wg_helper::Paths {
        tunel_wg_helper::Paths {
            iface: crate::wg_desk::iface_of(&self.wg_conf),
            conf: self.wg_conf.clone(),
            registry: self.cfg.registry_path.clone(),
            wg_command: self.wg_command.clone(),
        }
    }

    /// `host:port` for a listen address, with an unspecified host replaced by
    /// the server's own tunnel address, which is what the phone dials.
    fn reachable(&self, listen: &str) -> String {
        match listen.parse::<std::net::SocketAddr>() {
            Ok(addr) if addr.ip().is_unspecified() => {
                format!("{}.1:{}", self.cfg.wg.subnet_base, addr.port())
            }
            _ => listen.to_string(),
        }
    }

    fn updater(&self, args: &[&str]) -> UpdaterAnswer<String> {
        let mut cmd = std::process::Command::new(&self.updated_command);
        cmd.args(args);
        let out = run_bounded(cmd, COMMAND_DEADLINE)
            .map_err(|err| format!("{}: {err:#}", self.updated_command))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.trim();
        let said = said.strip_prefix("Error: ").unwrap_or(said);
        Err(if said.is_empty() {
            format!(
                "{} {} failed ({})",
                self.updated_command,
                args.join(" "),
                out.status
            )
        } else {
            said.to_string()
        })
    }
}

impl Host for DeskHost {
    fn ca_url(&self) -> String {
        format!("http://{}/ca.crt", self.reachable(&self.cfg.http_listen))
    }

    fn app_url(&self) -> String {
        format!("https://{}", self.reachable(&self.cfg.https_listen))
    }

    fn add_peer(&self, label: &str) -> anyhow::Result<NewPeer> {
        let enrolled = crate::wg_desk::enroll(&self.cfg, &self.wg_conf, &self.wg_command, label)?;
        Ok(NewPeer {
            public_key: enrolled.client_pub,
            address: enrolled.device_ip,
            client_config: enrolled.client_config,
        })
    }

    fn remove_peer(&self, public_key: &str) -> anyhow::Result<()> {
        let paths = self.paths();
        let held = tunel_wg_helper::wg_lock::hold(&paths.conf)
            .with_context(|| format!("locking {}", paths.conf.display()))?;
        let conf_text = crate::wg_desk::read_conf(&paths.conf)?;
        crate::wg_desk::remove_peer_held(&held, &paths, public_key, &conf_text)?;
        Ok(())
    }

    fn finishing_command(&self, public_key: &str) -> String {
        let mut cmd = format!(
            "sudo tunneld wg-revoke --config {}",
            self.config_path.display()
        );
        if self.wg_conf != std::path::Path::new(DEFAULT_WG_CONF) {
            cmd.push_str(&format!(" --wg-conf {}", self.wg_conf.display()));
        }
        cmd.push_str(&format!(" --peer {public_key}"));
        cmd
    }

    fn latest_handshake(&self, public_key: &str) -> anyhow::Result<u64> {
        let paths = self.paths();
        let mut cmd = std::process::Command::new(&paths.wg_command);
        cmd.args(["show", &paths.iface, "latest-handshakes"]);
        let out = run_bounded(cmd, COMMAND_DEADLINE).with_context(|| {
            format!(
                "running `{} show {} latest-handshakes`",
                paths.wg_command, paths.iface
            )
        })?;
        if !out.status.success() {
            anyhow::bail!(
                "`{} show {} latest-handshakes` failed ({}): {}",
                paths.wg_command,
                paths.iface,
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(handshake_of(
            &String::from_utf8_lossy(&out.stdout),
            public_key,
        ))
    }

    fn admin(&self, request: &serde_json::Value) -> anyhow::Result<serde_json::Value> {
        use std::io::{BufRead as _, BufReader, Write as _};
        let socket = self.cfg.admin_socket_path();
        let mut stream = std::os::unix::net::UnixStream::connect(&socket)
            .with_context(|| format!("connecting to {} (is tunneld running?)", socket.display()))?;
        stream.set_read_timeout(Some(COMMAND_DEADLINE))?;
        writeln!(stream, "{request}")?;
        stream.flush()?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        serde_json::from_str(line.trim())
            .with_context(|| format!("unreadable answer from {}", socket.display()))
    }

    fn device_address(&self, device_id: &str) -> anyhow::Result<Option<String>> {
        let reg = crate::registry::Registry::load_or_create(&self.cfg.registry_path)?;
        Ok(reg.device(device_id).and_then(|d| d.last_ip.clone()))
    }

    fn updater_list(&self) -> UpdaterAnswer<String> {
        self.updater(&["list"])
    }

    fn updater_trust(&self, fingerprint: &str) -> UpdaterAnswer<()> {
        self.updater(&["trust", fingerprint]).map(|_| ())
    }
}

/// Where `wg0.conf` lives unless a flag says otherwise.
pub const DEFAULT_WG_CONF: &str = "/etc/wireguard/wg0.conf";

/// The latest handshake `wg show <iface> latest-handshakes` reports for
/// `public_key`: one `<key>\t<seconds>` line per peer. A key it does not list
/// has not shaken hands.
pub fn handshake_of(table: &str, public_key: &str) -> u64 {
    table
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find(|(key, _)| key.trim() == public_key)
        .and_then(|(_, secs)| secs.trim().parse().ok())
        .unwrap_or(0)
}

/// Runs `cmd` to completion or kills it at `deadline`, collecting both
/// streams on their own threads so a large output cannot fill a pipe and
/// stall the child.
pub fn run_bounded(
    mut cmd: std::process::Command,
    deadline: Duration,
) -> anyhow::Result<std::process::Output> {
    use std::io::Read as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;
    // A process group of its own: a Ctrl-C at the terminal is delivered to
    // the whole foreground group, and a child it killed would read as that
    // command failing, not as the operator stopping.
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start it")?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut stderr = child.stderr.take().context("no stderr")?;
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("gave no answer within {} seconds", deadline.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(std::process::Output {
        status,
        stdout: out_reader.join().unwrap_or_default(),
        stderr: err_reader.join().unwrap_or_default(),
    })
}

// ---------------------------------------------------------------------------
// The real terminal.
// ---------------------------------------------------------------------------

/// The writing end of the pipe Ctrl-C is delivered on, or `-1`.
static STOP_WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The whole of what runs in signal context: one `write`, which is
/// async-signal-safe. Everything that answers the stop happens on the
/// ordinary thread that reads the pipe.
extern "C" fn on_stop_signal(_sig: libc::c_int) {
    let fd = STOP_WRITE_FD.load(std::sync::atomic::Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    let byte = *b"x";
    unsafe { libc::write(fd, byte.as_ptr() as *const libc::c_void, 1) };
}

/// Standard input and output, with Ctrl-C read off a self-pipe.
///
/// The handler stays installed for the whole run, deliberately without
/// `SA_RESETHAND`: the work a stop starts (closing the session, removing the
/// peer) is bounded, and a second Ctrl-C that killed the process halfway
/// through it would leave exactly the half-set-up state this command promises
/// not to.
pub struct TerminalPrompt {
    stop_read: libc::c_int,
}

impl TerminalPrompt {
    pub fn new() -> anyhow::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(anyhow::Error::new(std::io::Error::last_os_error())
                .context("opening the pipe Ctrl-C is delivered on"));
        }
        STOP_WRITE_FD.store(fds[1], std::sync::atomic::Ordering::SeqCst);
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_stop_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        for signal in [libc::SIGINT, libc::SIGTERM] {
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Err(anyhow::Error::new(std::io::Error::last_os_error())
                    .context(format!("installing the handler for signal {signal}")));
            }
        }
        Ok(TerminalPrompt { stop_read: fds[0] })
    }

    /// Empties the pipe, so one Ctrl-C answers one question.
    fn drain(&self) {
        let mut buf = [0u8; 64];
        while unsafe {
            libc::read(
                self.stop_read,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
            )
        } > 0
        {}
    }

    /// Polls the pipe, and standard input when `with_stdin`, for up to
    /// `timeout_ms` (`-1` is for ever). Answers (stopped, stdin readable).
    fn poll(&self, with_stdin: bool, timeout_ms: libc::c_int) -> (bool, bool) {
        let mut fds = [
            libc::pollfd {
                fd: self.stop_read,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let n = if with_stdin { 2 } else { 1 };
        loop {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), n, timeout_ms) };
            if rc >= 0 {
                break;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return (true, false);
            }
        }
        let stopped = fds[0].revents & libc::POLLIN != 0;
        let readable = with_stdin && fds[1].revents != 0;
        (stopped, readable)
    }
}

impl Prompt for TerminalPrompt {
    fn say(&mut self, text: &str) {
        use std::io::Write as _;
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
    }

    fn ask(&mut self) -> Input {
        let mut line = Vec::new();
        loop {
            let (stopped, readable) = self.poll(true, -1);
            if stopped {
                self.drain();
                return Input::Stop;
            }
            if !readable {
                continue;
            }
            let mut byte = [0u8; 1];
            let n = unsafe { libc::read(0, byte.as_mut_ptr() as *mut libc::c_void, 1) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Input::Stop;
            }
            if n == 0 {
                return Input::Stop;
            }
            if byte[0] == b'\n' {
                return Input::Line(String::from_utf8_lossy(&line).into_owned());
            }
            line.push(byte[0]);
        }
    }

    fn pause(&mut self, interval: Duration) -> bool {
        let ms = interval.as_millis().min(libc::c_int::MAX as u128) as libc::c_int;
        let (stopped, _) = self.poll(false, ms);
        if stopped {
            self.drain();
        }
        !stopped
    }
}

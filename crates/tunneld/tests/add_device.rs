//! `tunneld add-device`, driven through a scripted terminal and a recording
//! host.
//!
//! The expected words are the approved wording table's rows, copied here as
//! the table writes them (one line per row). What the command prints breaks a
//! row into lines at its title, sentences and numbered actions; joining those
//! lines with spaces must give the row back exactly, so a reworded sentence
//! fails here even though the printed layout differs from the table's.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Duration;
use tunneld::add_device::{self, Host, Input, NewPeer, Outcome, Prompt};

// The approved rows, verbatim.
const G0: &str = "Add a device to Tunel. This takes about five minutes. Press Ctrl-C at any time to stop. Nothing is left half set up.";
const G1: &str = "Step 1 of 6. Name. What should this device be called? (for example iPad)";
const G2: &str = "Step 2 of 6. WireGuard. WireGuard is a VPN app. It gives this device a private, encrypted connection to this computer. 1. Install WireGuard from the App Store. 2. Open it and tap +. 3. Choose Create from QR code and scan the code below. 4. Name the tunnel Tunel and allow the VPN. 5. Turn the tunnel on. [QR code] Waiting for the device to connect…";
const G2B: &str = "Connected.";
const G3: &str = "Step 3 of 6. Certificate. The certificate is a small non-executable info-file. Installing it lets Safari trust this computer's private address. 1. In Safari, open http://10.7.0.1:8080/ca.crt and allow the download. 2. Open Settings, tap Profile Downloaded, then Install. 3. In Settings, open General, About, Certificate Trust Settings, and turn on full trust for tunel local CA. Press Enter when done.";
const G4: &str = "Step 4 of 6. App. 1. In Safari, open https://10.7.0.1:8443. 2. Tap Share, then Add to Home Screen, then Add. 3. Open Tunel from the Home Screen. Press Enter when done.";
const G5: &str = "Step 5 of 6. Pairing. Type the code shown in your device's Tunel app:";
const G5B: &str = "Paired as iPad.";
const G5C: &str = "That code does not match. 2 tries left.";
const G6: &str = "Step 6 of 6. Deploy key. A deploy key approves Tunel updates from the device. Set one up now? (yes/no)";
const G6A: &str = "On the device, open Settings and tap Set up deploy key.";
const G6B: &str = "Type the fingerprint shown on the device:";
const G6C: &str = "Trusted.";
const G6D: &str = "No key with that fingerprint has arrived. Check the device and type it again.";
const G7: &str = "Done. iPad is added, with a deploy key.";
const G8: &str = "Stopped. The WireGuard entry for this device was removed.";
const G9: &str = "Pairing could not start. Run sudo tunneld add-device again.";
const G9B: &str = "No tries left. Run sudo tunneld add-device again.";
const G10: &str = "Open Tunel on the device once more to finish.";

const KEY: &str = "NEWPEERKEYNEWPEERKEYNEWPEERKEYNEWPEERKEY123=";
const CLIENT_CONFIG: &str = "[Interface]\nPrivateKey = x\n";
const FINGERPRINT: &str = "ab12cd34";

fn list_with(candidates: &[&str]) -> String {
    let mut out = String::from("pinned signers:\n  none\n\ncandidates awaiting `trust`:\n");
    if candidates.is_empty() {
        out.push_str("  none\n");
    }
    for c in candidates {
        out.push_str(&format!("  {c}\n"));
    }
    out.push_str("\nno pending stage\n");
    out
}

/// A terminal that answers from a script and records what was said.
///
/// `pause` succeeds until `stop_at_pause` is reached, which stands for Ctrl-C
/// pressed while the command waits; an exhausted script reads as end of input.
struct FakePrompt {
    said: Vec<String>,
    /// What a terminal would show: every `say`, and the blank line the
    /// operator's Enter leaves after each answer.
    screen: Vec<String>,
    lines: VecDeque<Input>,
    pauses: usize,
    stop_at_pause: Option<usize>,
    /// Set by the host to stand for Ctrl-C pressed while it was busy: the
    /// next question reads it as a stop.
    stop_pending: std::rc::Rc<std::cell::Cell<bool>>,
}

impl FakePrompt {
    fn new(lines: &[&str]) -> Self {
        FakePrompt {
            said: Vec::new(),
            screen: Vec::new(),
            lines: lines
                .iter()
                .map(|l| {
                    if *l == "^C" {
                        Input::Stop
                    } else {
                        Input::Line(l.to_string())
                    }
                })
                .collect(),
            pauses: 0,
            stop_at_pause: None,
            stop_pending: Default::default(),
        }
    }

    /// Everything said, one entry per `say`, with each multi-line entry
    /// joined by spaces as the table writes it, and the QR drawing replaced
    /// by the table's placeholder.
    fn transcript(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        // A blank line is layout; `screen` is where it is checked.
        for s in self.said.iter().filter(|s| !s.is_empty()) {
            if s == &add_device::qr(CLIENT_CONFIG).unwrap() {
                out.push("[QR code]".into());
            } else {
                out.push(s.lines().collect::<Vec<_>>().join(" "));
            }
        }
        // The QR sits inside G2: fold the three pieces into the one row.
        let mut folded = Vec::new();
        let mut i = 0;
        while i < out.len() {
            if i + 2 < out.len() && out[i + 1] == "[QR code]" {
                folded.push(format!("{} {} {}", out[i], out[i + 1], out[i + 2]));
                i += 3;
            } else {
                folded.push(out[i].clone());
                i += 1;
            }
        }
        folded
    }
}

impl Prompt for FakePrompt {
    fn say(&mut self, text: &str) {
        self.said.push(text.to_string());
        self.screen.extend(text.lines().map(str::to_string));
        if text.is_empty() {
            self.screen.push(String::new());
        }
    }
    fn ask(&mut self) -> Input {
        if self.stop_pending.replace(false) {
            return Input::Stop;
        }
        let input = self.lines.pop_front().unwrap_or(Input::Stop);
        if matches!(input, Input::Line(_)) {
            self.screen.push(String::new());
        }
        input
    }
    fn pause(&mut self, _interval: Duration) -> bool {
        self.pauses += 1;
        Some(self.pauses) != self.stop_at_pause
    }
}

/// The machine, scripted, recording every call in order.
struct FakeHost {
    calls: RefCell<Vec<String>>,
    handshakes: RefCell<VecDeque<u64>>,
    admin_answers: RefCell<VecDeque<serde_json::Value>>,
    addresses: RefCell<VecDeque<Option<String>>>,
    lists: RefCell<VecDeque<Result<String, String>>>,
    trusts: RefCell<VecDeque<Result<(), String>>>,
    remove_fails: bool,
    /// How many handshake polls fail before they answer.
    handshake_errors: std::cell::Cell<usize>,
    /// When set, Ctrl-C is pressed while the approve request is in flight.
    stop_during_approve: Option<std::rc::Rc<std::cell::Cell<bool>>>,
}

impl FakeHost {
    fn new() -> Self {
        FakeHost {
            calls: RefCell::new(Vec::new()),
            handshakes: RefCell::new(VecDeque::from([1_700_000_000])),
            admin_answers: RefCell::new(VecDeque::new()),
            addresses: RefCell::new(VecDeque::new()),
            lists: RefCell::new(VecDeque::new()),
            trusts: RefCell::new(VecDeque::new()),
            remove_fails: false,
            handshake_errors: std::cell::Cell::new(0),
            stop_during_approve: None,
        }
    }
    fn admin_says(self, answers: &[serde_json::Value]) -> Self {
        self.admin_answers
            .borrow_mut()
            .extend(answers.iter().cloned());
        self
    }
    fn addresses(self, seq: &[Option<&str>]) -> Self {
        self.addresses
            .borrow_mut()
            .extend(seq.iter().map(|a| a.map(str::to_string)));
        self
    }
    fn lists(self, seq: &[Result<String, String>]) -> Self {
        self.lists.borrow_mut().extend(seq.iter().cloned());
        self
    }
    fn trusts(self, seq: &[Result<(), String>]) -> Self {
        self.trusts.borrow_mut().extend(seq.iter().cloned());
        self
    }
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
    fn called(&self, prefix: &str) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    }
}

impl Host for FakeHost {
    fn ca_url(&self) -> String {
        "http://10.7.0.1:8080/ca.crt".into()
    }
    fn app_url(&self) -> String {
        "https://10.7.0.1:8443".into()
    }
    fn add_peer(&self, label: &str) -> anyhow::Result<NewPeer> {
        self.calls.borrow_mut().push(format!("add_peer {label}"));
        Ok(NewPeer {
            public_key: KEY.into(),
            address: "10.7.0.5".into(),
            client_config: CLIENT_CONFIG.into(),
        })
    }
    fn remove_peer(&self, public_key: &str) -> anyhow::Result<()> {
        self.calls
            .borrow_mut()
            .push(format!("remove_peer {public_key}"));
        if self.remove_fails {
            anyhow::bail!("wg set failed");
        }
        Ok(())
    }
    fn finishing_command(&self, public_key: &str) -> String {
        format!("sudo tunneld wg-revoke --config /etc/tunel/tunneld.toml --peer {public_key}")
    }
    fn latest_handshake(&self, public_key: &str) -> anyhow::Result<u64> {
        self.calls
            .borrow_mut()
            .push(format!("handshake {public_key}"));
        if self.handshake_errors.get() > 0 {
            self.handshake_errors.set(self.handshake_errors.get() - 1);
            anyhow::bail!("wg show failed");
        }
        Ok(self.handshakes.borrow_mut().pop_front().unwrap_or(0))
    }
    fn admin(&self, request: &serde_json::Value) -> anyhow::Result<serde_json::Value> {
        self.calls.borrow_mut().push(format!("admin {request}"));
        if request.get("approve_pairing").is_some() {
            if let Some(stop) = &self.stop_during_approve {
                stop.set(true);
            }
        }
        match self.admin_answers.borrow_mut().pop_front() {
            // A scripted answer that never arrives: the socket failed.
            Some(answer) if answer == lost() => anyhow::bail!("the answer was lost"),
            Some(answer) => Ok(answer),
            None => anyhow::bail!("no scripted admin answer for {request}"),
        }
    }
    fn device_address(&self, device_id: &str) -> anyhow::Result<Option<String>> {
        self.calls.borrow_mut().push(format!("address {device_id}"));
        Ok(self.addresses.borrow_mut().pop_front().unwrap_or(None))
    }
    fn updater_list(&self) -> Result<String, String> {
        self.calls.borrow_mut().push("updater list".into());
        self.lists
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(list_with(&[])))
    }
    fn updater_trust(&self, fingerprint: &str) -> Result<(), String> {
        self.calls
            .borrow_mut()
            .push(format!("updater trust {fingerprint}"));
        self.trusts.borrow_mut().pop_front().unwrap_or(Ok(()))
    }
}

fn session() -> serde_json::Value {
    serde_json::json!({ "session": "s1" })
}
fn paired(noted: bool) -> serde_json::Value {
    serde_json::json!({ "paired": "dev-9", "address_noted": noted })
}
fn wrong(left: u64) -> serde_json::Value {
    serde_json::json!({ "refused": "wrong_code", "tries_left": left })
}
/// Stands for an admin request whose answer never came back.
fn lost() -> serde_json::Value {
    serde_json::json!({ "lost": true })
}
fn cancelled() -> serde_json::Value {
    serde_json::json!({ "closed": "cancelled" })
}

/// A host that pairs at the first code and has the candidate waiting.
fn happy_host() -> FakeHost {
    FakeHost::new()
        .admin_says(&[session(), paired(true)])
        .addresses(&[Some("10.7.0.5")])
        .lists(&[Ok(list_with(&[])), Ok(list_with(&[FINGERPRINT]))])
}

/// The whole walkthrough, word for word, and what the machine was asked.
#[test]
fn the_happy_path_says_every_step_and_ends_done() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482 913", "yes", FINGERPRINT]);
    let env = happy_host();
    let outcome = add_device::run(&mut io, &env);
    assert_eq!(outcome, Outcome::Done { deploy_key: true });
    assert_eq!(
        io.transcript(),
        vec![G0, G1, G2, G2B, G3, G4, G5, G5B, G6, G6A, G6B, G6C, G7]
    );
    assert_eq!(
        env.calls(),
        vec![
            "add_peer iPad".to_string(),
            format!("handshake {KEY}"),
            r#"admin {"open_pairing":{"name":"iPad","peer_ip":"10.7.0.5","ttl_ms":900000}}"#.into(),
            r#"admin {"approve_pairing":{"code":"482913","session":"s1"}}"#.into(),
            "address dev-9".into(),
            "updater list".into(),
            "updater list".into(),
            format!("updater trust {FINGERPRINT}"),
        ]
    );
}

/// Ctrl-C while the name is asked: nothing was made, so nothing is removed,
/// and the sentence does not claim a WireGuard entry was.
#[test]
fn a_stop_at_the_name_touches_nothing() {
    let mut io = FakePrompt::new(&["^C"]);
    let env = FakeHost::new();
    assert_eq!(add_device::run(&mut io, &env), Outcome::Stopped);
    assert_eq!(io.transcript(), vec![G0, G1, "Stopped."]);
    assert!(env.calls().is_empty(), "{:?}", env.calls());
}

/// Ctrl-C while waiting for the handshake removes the peer by its key.
#[test]
fn a_stop_while_waiting_for_the_handshake_removes_the_peer() {
    let mut io = FakePrompt::new(&["iPad"]);
    io.stop_at_pause = Some(3);
    let env = FakeHost::new();
    env.handshakes.borrow_mut().clear();
    assert_eq!(add_device::run(&mut io, &env), Outcome::Stopped);
    assert_eq!(io.transcript(), vec![G0, G1, G2, G8]);
    assert_eq!(env.called(&format!("remove_peer {KEY}")), 1);
    assert_eq!(env.called("admin"), 0, "no session was ever opened");
}

/// Ctrl-C at the certificate and at the app steps.
#[test]
fn a_stop_at_steps_3_and_4_removes_the_peer() {
    for (lines, said) in [
        (vec!["iPad", "^C"], vec![G0, G1, G2, G2B, G3, G8]),
        (vec!["iPad", "", "^C"], vec![G0, G1, G2, G2B, G3, G4, G8]),
    ] {
        let mut io = FakePrompt::new(&lines);
        let env = FakeHost::new();
        assert_eq!(add_device::run(&mut io, &env), Outcome::Stopped);
        assert_eq!(io.transcript(), said);
        assert_eq!(env.called(&format!("remove_peer {KEY}")), 1);
    }
}

/// Ctrl-C at the code: the session is closed *before* the peer goes, so an
/// approval cannot land on a device whose tunnel is being taken away.
#[test]
fn a_stop_at_the_code_closes_the_session_then_removes_the_peer() {
    let mut io = FakePrompt::new(&["iPad", "", "", "^C"]);
    let env = FakeHost::new().admin_says(&[session(), cancelled()]);
    assert_eq!(add_device::run(&mut io, &env), Outcome::Stopped);
    assert_eq!(io.transcript(), vec![G0, G1, G2, G2B, G3, G4, G5, G8]);
    let calls = env.calls();
    let close = calls
        .iter()
        .position(|c| c == r#"admin {"close_pairing":{"session":"s1"}}"#)
        .expect("the session was closed");
    let remove = calls
        .iter()
        .position(|c| c == &format!("remove_peer {KEY}"))
        .expect("the peer was removed");
    assert!(close < remove, "{calls:?}");
}

/// A close that answers `already_paired`: the approval won, so the tunnel is
/// kept and the walkthrough goes on as paired.
#[test]
fn a_stop_that_lost_to_an_approval_keeps_the_tunnel_and_goes_on() {
    let mut io = FakePrompt::new(&["iPad", "", "", "^C", "no"]);
    let env = FakeHost::new()
        .admin_says(&[
            session(),
            serde_json::json!({ "closed": "already_paired", "device_id": "dev-9" }),
        ])
        .addresses(&[Some("10.7.0.5")]);
    assert_eq!(
        add_device::run(&mut io, &env),
        Outcome::Done { deploy_key: false }
    );
    assert_eq!(env.called("remove_peer"), 0, "{:?}", env.calls());
    assert_eq!(
        io.transcript(),
        vec![G0, G1, G2, G2B, G3, G4, G5, G5B, G6, "Done. iPad is added."]
    );
}

/// Ctrl-C at step 6: after pairing the tunnel is kept.
#[test]
fn a_stop_at_the_deploy_key_keeps_the_tunnel() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913", "^C"]);
    let env = happy_host();
    assert_eq!(add_device::run(&mut io, &env), Outcome::StoppedAfterPairing);
    assert_eq!(env.called("remove_peer"), 0);
    assert_eq!(io.transcript().last().unwrap(), "Stopped.");
}

/// A removal that fails prints the command that finishes it, naming the key.
#[test]
fn a_failed_removal_prints_the_finishing_command() {
    let mut io = FakePrompt::new(&["iPad", "^C"]);
    let mut env = FakeHost::new();
    env.remove_fails = true;
    assert_eq!(add_device::run(&mut io, &env), Outcome::RemovalFailed);
    let said = io.transcript();
    assert!(!said.contains(&G8.to_string()), "{said:?}");
    assert_eq!(
        said.last().unwrap(),
        &format!("sudo tunneld wg-revoke --config /etc/tunel/tunneld.toml --peer {KEY}")
    );
}

/// Three wrong codes: two sentences counting down, then the step ends, the
/// session is closed and the peer removed.
#[test]
fn three_wrong_codes_end_pairing_and_remove_the_peer() {
    let mut io = FakePrompt::new(&["iPad", "", "", "111111", "222222", "333333"]);
    let env = FakeHost::new().admin_says(&[session(), wrong(2), wrong(1), wrong(0), cancelled()]);
    assert_eq!(add_device::run(&mut io, &env), Outcome::PairingRefused);
    assert_eq!(
        io.transcript(),
        vec![
            G0,
            G1,
            G2,
            G2B,
            G3,
            G4,
            G5,
            G5C,
            "Type the code shown in your device's Tunel app:",
            "That code does not match. 1 try left.",
            "Type the code shown in your device's Tunel app:",
            G9B,
            G8,
        ]
    );
    assert_eq!(env.called(&format!("remove_peer {KEY}")), 1);
    assert_eq!(env.called("admin {\"approve_pairing\""), 3);
}

/// Any other refusal, from open or approve, is G9 and a clean end.
/// (`no_request` is not one: see `no_request_asks_for_the_code_again`.)
#[test]
fn any_other_refusal_is_g9_and_removes_the_peer() {
    for answers in [
        vec![serde_json::json!({ "refused": "busy" })],
        vec![
            session(),
            serde_json::json!({ "refused": "enrol_failed", "error": "x" }),
            cancelled(),
        ],
        // A session that is over (expired, used, out of tries) is not
        // waited on: the code loop ends.
        vec![
            session(),
            serde_json::json!({ "refused": "no_session" }),
            cancelled(),
        ],
    ] {
        let mut io = FakePrompt::new(&["iPad", "", "", "482913"]);
        let env = FakeHost::new().admin_says(&answers);
        assert_eq!(add_device::run(&mut io, &env), Outcome::PairingRefused);
        let said = io.transcript();
        assert_eq!(&said[said.len() - 2..], [G9, G8], "{answers:?}");
        assert_eq!(env.called(&format!("remove_peer {KEY}")), 1);
    }
}

/// `address_noted: false`: G10 while the record is read again, and done once
/// the address is there.
#[test]
fn a_missing_address_is_waited_for() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913", "no"]);
    let env = FakeHost::new()
        .admin_says(&[session(), paired(false)])
        .addresses(&[None, None, Some("10.7.0.5")]);
    assert_eq!(
        add_device::run(&mut io, &env),
        Outcome::Done { deploy_key: false }
    );
    let said = io.transcript();
    assert_eq!(said[7..10], [G5B, G10, G6]);
    assert_eq!(env.called("address dev-9"), 3);
}

/// The wait for the address is bounded; at its end G10 again, a failing exit,
/// and nothing removed.
#[test]
fn an_address_that_never_comes_ends_without_removing_anything() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913"]);
    let env = FakeHost::new().admin_says(&[session(), paired(false)]);
    let outcome = add_device::run(&mut io, &env);
    assert_eq!(outcome, Outcome::AddressMissing);
    assert!(!outcome.success());
    let said = io.transcript();
    assert_eq!(said[said.len() - 3..], [G5B, G10, G10]);
    assert_eq!(env.called("remove_peer"), 0);
    let polls =
        (add_device::ADDRESS_WAIT.as_millis() / add_device::ADDRESS_POLL.as_millis()) as usize;
    assert_eq!(env.called("address dev-9"), polls + 1);
}

/// A wrong fingerprint names no waiting candidate: G6d, then the right one.
#[test]
fn a_wrong_fingerprint_then_the_right_one() {
    let mut io = FakePrompt::new(&["yes", "ffffffff", FINGERPRINT]);
    let env = FakeHost::new().lists(&[
        Ok(list_with(&[FINGERPRINT])),
        Ok(list_with(&[FINGERPRINT])),
        Ok(list_with(&[FINGERPRINT])),
    ]);
    assert_eq!(add_device::run_key_only(&mut io, &env), Outcome::KeyTrusted);
    assert_eq!(io.transcript(), vec![G6, G6A, G6B, G6D, G6C]);
    assert_eq!(env.called("updater trust"), 1, "only the typed, listed key");
    assert_eq!(env.called(&format!("updater trust {FINGERPRINT}")), 1);
}

/// The updater refusing `trust` is shown in its own words, and the operator
/// may type again.
#[test]
fn a_refused_trust_shows_the_updaters_words_and_retries() {
    let mut io = FakePrompt::new(&["yes", FINGERPRINT, FINGERPRINT]);
    let env = FakeHost::new()
        .lists(&[
            Ok(list_with(&[FINGERPRINT])),
            Ok(list_with(&[FINGERPRINT])),
            Ok(list_with(&[FINGERPRINT])),
        ])
        .trusts(&[Err("candidate is a weak point".into()), Ok(())]);
    assert_eq!(add_device::run_key_only(&mut io, &env), Outcome::KeyTrusted);
    assert_eq!(
        io.transcript(),
        vec![G6, G6A, G6B, "candidate is a weak point", G6B, G6C]
    );
}

/// An updater that does not answer is said so, in its own words, and the
/// device is still added, without a key.
#[test]
fn an_unreachable_updater_is_said_and_the_device_is_still_added() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913"]);
    let env = FakeHost::new()
        .admin_says(&[session(), paired(true)])
        .addresses(&[Some("10.7.0.5")])
        .lists(&[Err("tunel-updated: could not start it".into())]);
    assert_eq!(
        add_device::run(&mut io, &env),
        Outcome::Done { deploy_key: false }
    );
    let said = io.transcript();
    assert_eq!(
        said[said.len() - 2..],
        ["tunel-updated: could not start it", "Done. iPad is added."]
    );
    assert_eq!(env.called("updater trust"), 0);
}

/// `--key-only` is step 6 and nothing else: no peer, no pairing.
#[test]
fn key_only_runs_step_6_alone() {
    let mut io = FakePrompt::new(&["yes", FINGERPRINT]);
    let env = FakeHost::new().lists(&[Ok(list_with(&[])), Ok(list_with(&[FINGERPRINT]))]);
    assert_eq!(add_device::run_key_only(&mut io, &env), Outcome::KeyTrusted);
    assert_eq!(io.transcript(), vec![G6, G6A, G6B, G6C]);
    assert_eq!(
        env.calls(),
        vec![
            "updater list",
            "updater list",
            &format!("updater trust {FINGERPRINT}")
        ]
    );

    let mut io = FakePrompt::new(&[]);
    let env = FakeHost::new().lists(&[Err("no updater".into())]);
    let outcome = add_device::run_key_only(&mut io, &env);
    assert_eq!(outcome, Outcome::UpdaterUnavailable);
    assert!(!outcome.success());
    assert_eq!(io.transcript(), vec!["no updater"]);
}

/// The handshake wait is bounded; at its end the operator is asked, and
/// Enter waits again.
#[test]
fn a_slow_handshake_offers_to_keep_waiting() {
    let polls =
        (add_device::HANDSHAKE_WAIT.as_millis() / add_device::HANDSHAKE_POLL.as_millis()) as usize;
    let mut io = FakePrompt::new(&["iPad", "", "^C"]);
    let env = FakeHost::new();
    {
        let mut h = env.handshakes.borrow_mut();
        h.clear();
        // Nothing for the first wait and its closing look, then a handshake.
        h.extend(std::iter::repeat_n(0, polls + 1));
        h.push_back(1_700_000_000);
    }
    assert_eq!(add_device::run(&mut io, &env), Outcome::Stopped);
    assert_eq!(
        io.transcript(),
        vec![
            G0,
            G1,
            G2,
            "Press Enter to keep waiting, or Ctrl-C to stop.",
            G2B,
            G3,
            G8
        ]
    );
}

/// A blank or too long name is asked for again, with the rename screen's
/// sentences.
#[test]
fn a_name_must_be_one_the_registry_takes() {
    let long = "x".repeat(33);
    let mut io = FakePrompt::new(&["  ", &long, " iPad ", "^C"]);
    let env = FakeHost::new();
    add_device::run(&mut io, &env);
    assert_eq!(
        io.transcript()[..5],
        [G0, G1, "Enter a name.", "Use at most 32 characters.", G2]
    );
    assert_eq!(env.calls()[0], "add_peer iPad");
}

/// `tunel-updated list` read for its candidates only.
#[test]
fn candidates_are_read_from_their_own_heading() {
    let text = "pinned signers:\n  11111111\n\ncandidates awaiting `trust`:\n  ab12cd34\n  deadbeef\n\npending stage:\n  request_id      22222222\n";
    assert_eq!(
        add_device::listed_candidates(text),
        vec!["ab12cd34".to_string(), "deadbeef".to_string()]
    );
    assert!(add_device::listed_candidates(&list_with(&[])).is_empty());
}

/// `wg show <iface> latest-handshakes` read for one key exactly.
#[test]
fn the_handshake_is_read_for_the_exact_key() {
    let table = format!("OTHER=\t1700000001\n{KEY}\t0\n");
    assert_eq!(add_device::handshake_of(&table, KEY), 0);
    let table = format!("OTHER=\t1700000001\n{KEY}\t1700000002\n");
    assert_eq!(add_device::handshake_of(&table, KEY), 1_700_000_002);
    assert_eq!(add_device::handshake_of("", KEY), 0);
}

/// An approve whose answer was lost, and a close that cannot be confirmed:
/// the device may have paired, so its tunnel is left in place and the
/// command that removes it is printed instead.
#[test]
fn an_approval_in_doubt_is_never_followed_by_a_removal() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913"]);
    let env = FakeHost::new().admin_says(&[session(), lost(), lost()]);
    let outcome = add_device::run(&mut io, &env);
    assert_eq!(outcome, Outcome::PeerKept);
    assert!(!outcome.success());
    assert_eq!(env.called("remove_peer"), 0, "{:?}", env.calls());
    assert_eq!(
        env.called(r#"admin {"close_pairing""#),
        1,
        "the close was tried"
    );
    let said = io.transcript();
    assert_eq!(
        said[said.len() - 2..],
        [
            G9.to_string(),
            format!("sudo tunneld wg-revoke --config /etc/tunel/tunneld.toml --peer {KEY}")
        ]
    );
}

/// The same lost answer, but the close positively says `cancelled`: nothing
/// paired, so the peer goes as on any other stop.
#[test]
fn an_approval_in_doubt_ruled_out_by_the_close_still_removes() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913"]);
    let env = FakeHost::new().admin_says(&[session(), lost(), cancelled()]);
    assert_eq!(add_device::run(&mut io, &env), Outcome::PairingRefused);
    assert_eq!(env.called(&format!("remove_peer {KEY}")), 1);
    let said = io.transcript();
    assert_eq!(said[said.len() - 2..], [G9, G8]);
}

/// `already_paired` keeps the tunnel even when it names no device.
#[test]
fn already_paired_without_a_device_id_keeps_the_tunnel() {
    let mut io = FakePrompt::new(&["iPad", "", "", "^C"]);
    let env =
        FakeHost::new().admin_says(&[session(), serde_json::json!({ "closed": "already_paired" })]);
    assert_eq!(add_device::run(&mut io, &env), Outcome::StoppedAfterPairing);
    assert_eq!(env.called("remove_peer"), 0, "{:?}", env.calls());
    assert_eq!(io.transcript().last().unwrap(), "Stopped.");
}

/// `no_request`: the phone has not submitted yet. The code is asked for
/// again, no try is spent and nothing is torn down.
#[test]
fn no_request_asks_for_the_code_again() {
    let mut io = FakePrompt::new(&["iPad", "", "", "111111", "482913", "no"]);
    let env = FakeHost::new()
        .admin_says(&[
            session(),
            serde_json::json!({ "refused": "no_request" }),
            paired(true),
        ])
        .addresses(&[Some("10.7.0.5")]);
    assert_eq!(
        add_device::run(&mut io, &env),
        Outcome::Done { deploy_key: false }
    );
    let said = io.transcript();
    assert_eq!(
        said[6..9],
        [G5, "Type the code shown in your device's Tunel app:", G5B]
    );
    assert_eq!(env.called(r#"admin {"approve_pairing""#), 2);
    assert_eq!(env.called("remove_peer"), 0);
    assert_eq!(env.called(r#"admin {"close_pairing""#), 0);
}

/// A failed `wg show` is "not yet": the wait goes on and the next poll's
/// handshake ends the step.
#[test]
fn a_failed_handshake_poll_is_not_yet() {
    let mut io = FakePrompt::new(&["iPad", "^C"]);
    let env = FakeHost::new();
    env.handshake_errors.set(2);
    assert_eq!(add_device::run(&mut io, &env), Outcome::Stopped);
    assert_eq!(io.transcript()[..5], [G0, G1, G2, G2B, G3]);
    assert_eq!(env.called(&format!("handshake {KEY}")), 3);
}

/// Ctrl-C pressed while the approve request is in flight, and the approve
/// pairs: the stop is honoured at the next question, after pairing, so the
/// tunnel is kept.
#[test]
fn a_stop_during_an_approve_that_pairs_keeps_the_tunnel() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482913", "yes"]);
    let mut env = happy_host();
    env.stop_during_approve = Some(io.stop_pending.clone());
    assert_eq!(add_device::run(&mut io, &env), Outcome::StoppedAfterPairing);
    assert_eq!(env.called("remove_peer"), 0);
    let said = io.transcript();
    assert_eq!(said[said.len() - 3..], [G5B, G6, "Stopped."]);
}

/// On a terminal every step after the first opens on one blank line: the Enter
/// after the last answer leaves it, and step 6 follows output with no answer
/// between, so the walkthrough has to say it.
#[test]
fn every_step_after_the_first_is_preceded_by_exactly_one_blank_line() {
    let mut io = FakePrompt::new(&["iPad", "", "", "482 913", "yes", FINGERPRINT]);
    add_device::run(&mut io, &happy_host());
    let mut seen = 0;
    for (i, line) in io.screen.iter().enumerate() {
        let Some(n) = line.strip_prefix("Step ").and_then(|r| r.split(' ').next()) else {
            continue;
        };
        seen += 1;
        if n == "1" {
            continue;
        }
        assert!(i >= 2, "{line}");
        assert_eq!(io.screen[i - 1], "", "no blank before: {line}");
        assert_ne!(io.screen[i - 2], "", "two blanks before: {line}");
    }
    assert_eq!(seen, 6, "{:?}", io.screen);
}

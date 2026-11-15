//! What the control plane will hand over as a preview, what it refuses, and
//! who it tells about the token.
//!
//! Most of this file is pure functions over a root path and a device-supplied
//! name, so every test is a directory and a call. The last section is the
//! dispatcher's `preview` arm, which is where the capability is minted — the
//! one part of previewing that decides who gets authority over a file, and
//! therefore the part that has to be driven through a real frame rather than
//! called directly.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use tunel_cp::preview::{
    open, open_preview, resolve, verify, PreviewKind, PreviewRefusal, VerifiedPreview,
};
use tunel_cp::read::PREVIEW_MAX_BYTES;

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write(path: PathBuf, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
}

/// A file of exactly `len` bytes, made sparse: nothing here reads its contents,
/// and thirty-two megabytes of real zeroes is a slow way to say "too large".
/// A sparse file of `len` bytes that begins as a PDF, so that its size is the
/// only thing about it a preview could refuse.
fn write_of_len(path: PathBuf, len: u64) {
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(b"%PDF-1.7\n").unwrap();
    f.set_len(len).unwrap();
}

#[test]
fn a_pdf_is_recognised_by_its_first_bytes_not_its_name() {
    let d = tempdir();
    write(d.path().join("report.txt"), b"%PDF-1.7\n...");
    let ok = open_preview(d.path(), "report.txt").expect("openable");
    assert_eq!(ok.kind(), PreviewKind::Pdf);
}

/// A PDF is the only thing a preview serves, and the name is a claim the file
/// makes about itself: a page a model saved as `.pdf` is refused, and so is a
/// file with no bytes to say what it is. Asked of `verify` directly as well as
/// through `open_preview`, because `verify` is the one place the kind is
/// decided.
#[test]
fn a_pdf_named_file_holding_html_is_not_previewable() {
    let d = tempdir();
    write(
        d.path().join("notreally.pdf"),
        b"<html><body>hi</body></html>",
    );
    write(d.path().join("real.pdf"), b"%PDF-1.7\n1 0 obj");
    write(d.path().join("empty.pdf"), b"");
    // Shorter than the signature, and a prefix of it.
    write(d.path().join("short.pdf"), b"%PD");

    let verify_named = |name: &str| {
        let file = tunel_cp::preview::open(&d.path().join(name)).expect("openable");
        tunel_cp::preview::verify(file, d.path())
    };
    assert_eq!(
        verify_named("notreally.pdf").map(|p| p.kind()),
        Err(PreviewRefusal::NotPreviewable)
    );
    assert_eq!(
        verify_named("empty.pdf").map(|p| p.kind()),
        Err(PreviewRefusal::NotPreviewable)
    );
    assert_eq!(
        verify_named("short.pdf").map(|p| p.kind()),
        Err(PreviewRefusal::NotPreviewable)
    );
    assert_eq!(
        verify_named("real.pdf").map(|p| p.kind()),
        Ok(PreviewKind::Pdf)
    );
    assert_eq!(
        open_preview(d.path(), "notreally.pdf").map(|p| p.kind()),
        Err(PreviewRefusal::NotPreviewable)
    );
}

#[test]
fn a_file_above_the_ceiling_is_refused_with_its_own_word() {
    let d = tempdir();
    write_of_len(d.path().join("huge.pdf"), PREVIEW_MAX_BYTES + 1);
    // `File` implements no `PartialEq`, so the `Result` cannot be compared
    // whole; the refusal is matched instead.
    assert!(matches!(
        open_preview(d.path(), "huge.pdf"),
        Err(PreviewRefusal::TooLarge)
    ));
}

#[test]
fn a_file_at_the_ceiling_is_not_refused() {
    let d = tempdir();
    write_of_len(d.path().join("exactly.bin"), PREVIEW_MAX_BYTES);
    let ok = open_preview(d.path(), "exactly.bin").expect("openable");
    assert_eq!(ok.len(), PREVIEW_MAX_BYTES);
}

#[test]
fn a_directory_is_not_previewable() {
    let d = tempdir();
    std::fs::create_dir(d.path().join("sub")).unwrap();
    assert!(matches!(
        open_preview(d.path(), "sub"),
        Err(PreviewRefusal::NotAFile)
    ));
}

#[test]
fn nothing_at_the_path_is_refused_as_absent() {
    let d = tempdir();
    assert!(matches!(
        open_preview(d.path(), "gone.html"),
        Err(PreviewRefusal::NotFound)
    ));
}

// Containment is `resolve_within`'s and nothing here re-implements it.
#[test]
fn a_path_outside_the_root_is_refused() {
    let d = tempdir();
    assert!(open_preview(d.path(), "../../etc/passwd").is_err());
}

// `resolve_within`'s answer is a claim about the filesystem at the moment it
// was read. The descriptor is what is served, so the descriptor is what is
// checked — a symlink swapped in between would otherwise redirect the preview
// to any file the operator can read.
//
// This one needs a seam or it is untestable: `open_preview` is atomic from the
// caller's side, so a test cannot interpose between resolve and open. The
// module is written in three steps — `resolve`, `open`, `verify` — and
// `open_preview` composes them; this drives the three directly and swaps the
// path in between. A test that cannot express the race would be written as a
// stand-in that always passes, which is the "never failed" test this project's
// rules forbid.
fn swap_for_symlink_after_resolve(
    root: &Path,
    rel: &str,
    target: PathBuf,
) -> Result<VerifiedPreview, PreviewRefusal> {
    let resolved = resolve(root, rel)?;
    // The window `resolve_within`'s own doc names: the name it just agreed is
    // inside the root now points somewhere else, and the open below follows it.
    std::fs::remove_file(&resolved).unwrap();
    std::os::unix::fs::symlink(&target, &resolved).unwrap();
    let file = open(&resolved)?;
    verify(file, root)
}

/// The same three steps with nothing swapped, so the refusal above is the swap
/// and not the seam.
fn no_swap_after_resolve(root: &Path, rel: &str) -> Result<VerifiedPreview, PreviewRefusal> {
    let resolved = resolve(root, rel)?;
    let file = open(&resolved)?;
    verify(file, root)
}

#[test]
fn the_file_that_was_opened_is_the_file_that_was_resolved() {
    let d = tempdir();
    let outside = tempdir();
    write(outside.path().join("secret"), b"%PDF-1.7");
    write(d.path().join("ok.pdf"), b"%PDF-1.7");
    let swapped = swap_for_symlink_after_resolve(d.path(), "ok.pdf", outside.path().join("secret"));
    // The variant, not merely `is_err()`: `TooLarge` and `NotAFile` are also
    // errors, and either would let a re-check that had stopped working look
    // like one that still refused.
    assert!(
        matches!(swapped, Err(PreviewRefusal::NotFound)),
        "an opened descriptor must be re-checked against the root"
    );
}

#[test]
fn the_same_steps_without_a_swap_still_preview() {
    let d = tempdir();
    write(d.path().join("ok.pdf"), b"%PDF-1.7");
    let ok = no_swap_after_resolve(d.path(), "ok.pdf").expect("openable");
    assert_eq!(ok.kind(), PreviewKind::Pdf);
    assert_eq!(ok.len(), 8);
}

#[test]
fn a_symlink_to_a_file_inside_the_root_is_previewable() {
    let d = tempdir();
    write(d.path().join("real.pdf"), b"%PDF-1.7");
    std::os::unix::fs::symlink(d.path().join("real.pdf"), d.path().join("link.pdf")).unwrap();
    let ok = open_preview(d.path(), "link.pdf").expect("openable");
    assert_eq!(ok.kind(), PreviewKind::Pdf);
}

/// The word the kind is spelled with on the wire, which is the one both the
/// receiving daemon and the phone accept — a handler that spelled it `PDF`
/// would have every preview refused downstream.
#[test]
fn a_kind_is_spelled_the_way_the_wire_spells_it() {
    assert_eq!(PreviewKind::Pdf.as_str(), "pdf");
    assert_eq!(PreviewKind::Pdf.as_str(), proto::payload::PREVIEW_KIND_PDF);
}

/// The length is a bound on the read, not a label on it: what a route is handed
/// stops at the ceiling whether or not the route remembers to stop.
#[test]
fn what_is_handed_over_reads_no_further_than_the_length_verified() {
    use std::io::Read;
    let d = tempdir();
    write(d.path().join("doc.pdf"), b"%PDF-1.7 a short document");
    let ok = open_preview(d.path(), "doc.pdf").expect("openable");
    let len = ok.len();
    let mut reader = ok.into_reader();
    // The file grows after it was verified — a resident writing to its own
    // working directory is the ordinary case, not an attack.
    let mut grown = std::fs::OpenOptions::new()
        .append(true)
        .open(d.path().join("doc.pdf"))
        .unwrap();
    std::io::Write::write_all(&mut grown, &vec![b'x'; 4096]).unwrap();
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out.len() as u64, len);
}

// ----------------------------------------------- the mint, through a frame

mod minting {
    use std::path::Path;

    use proto::frame::{Frame, PROTO_V};
    use proto::identity::{signed_body, Keys};
    use proto::link::{CpToTun, TunToCp};
    use tunel_cp::launcher::unit_for;
    use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
    use tunel_cp::testing::{CpBuilder, TestCp};
    use tunneld::preview::{Clock, TokenStore};

    /// The device whose session asks. Named, because the assertion that
    /// matters here is that the answer went to *this* device.
    const ASKED: &str = "phone-a";

    /// The device a malicious body names instead. It must reach nothing.
    const NAMED: &str = "phone-b";

    const DOCUMENT: &[u8] = b"%PDF-1.7 a document a resident wrote";

    /// A running handoff listener, and the store it fills.
    ///
    /// The real one from `tunneld`, not a stand-in: the token this test
    /// asserts about is only worth anything if the descriptor it names
    /// actually arrived, and a stand-in listener that accepted the connection
    /// and dropped the ancillary data would let every assertion here pass with
    /// the file never delivered.
    struct Tunnel {
        store: TokenStore,
        _runtime: tokio::runtime::Runtime,
    }

    impl Tunnel {
        fn listening_on(sock: &Path) -> Self {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let guard = runtime.enter();
            let listener = tunneld::preview::bind(sock).expect("bind the preview socket");
            drop(guard);
            let store = TokenStore::new(Clock::system());
            let serving = store.clone();
            runtime.spawn(async move { tunneld::preview::serve(listener, serving).await });
            Self {
                store,
                _runtime: runtime,
            }
        }
    }

    /// A session on disk whose working directory holds one previewable file.
    ///
    /// Inserted straight into the registry: these tests are about what a
    /// preview does with a session that already exists, not about how one gets
    /// there.
    fn session_with_a_document(cp: &TestCp, model_id: &str) {
        let dir = cp.dir.path().join("work");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("doc.pdf"), DOCUMENT).unwrap();
        let mut registry = Registry::load_or_create(&cp.cfg.registry_path).unwrap();
        registry
            .insert(ResidentRecord {
                model_id: model_id.to_string(),
                unit: unit_for(model_id),
                dir: dir.clone(),
                mandate_path: dir.join("agents/mandate.md"),
                session_id: None,
                state: ResidentState::Running,
                last_trace_ts: 0,
                disk_bytes: 0,
                reason: None,
                created_at: 0,
                state_since: 0,
                legacy_declared_at: None,
                marks_owed: Vec::new(),
                imported_through: None,
                import_owed: None,
                harness: proto::harness::Harness::ClaudeCode,
                last_seen_turn_id: None,
                harness_model: None,
                provider: None,
                name: String::new(),
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                capabilities: proto::payload::ResidentCapabilities {
                    coordinator: false,
                    can_spawn: false,
                },
                execution: Default::default(),
            })
            .unwrap();
    }

    /// A signed `preview` frame, with `device_id` bolted onto the envelope
    /// where no signature covers it — the shape a device would use if naming
    /// its own recipient were possible.
    /// A nonce of its own for each frame this helper builds.
    ///
    /// A signed command is single-use per device, so two mints asked for under
    /// one nonce are one mint and a replay of it — which is the behaviour, and
    /// would make "two mints do not produce the same token" a test of nothing.
    fn a_fresh_nonce() -> String {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!(
            "p-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        )
    }

    fn preview_frame(model_id: &str, path: &str) -> Frame {
        let mut body = signed_body(
            &Keys::generate(),
            &serde_json::json!({
                "action": "preview",
                "model_id": model_id,
                "path": path,
                "nonce": a_fresh_nonce(),
                // Stamped as the app stamps every command it signs: an
                // unstamped one is refused as stale and mints nothing.
                "issued_at": proto::frame::now_ms(),
            }),
        );
        body["device_id"] = serde_json::json!(NAMED);
        Frame {
            v: PROTO_V,
            channel: "control".into(),
            model_id: Some(model_id.to_string()),
            seq: 0,
            ts: 0,
            kind: "preview".into(),
            content_type: "application/json".into(),
            body: Some(body),
            blob_ref: None,
            part: None,
            parts: None,
        }
    }

    /// `preview_frame` as an app that predates the PDF-only preview signs it:
    /// with `scripts` inside the signed bytes.
    fn scripted_preview_frame(model_id: &str, path: &str) -> Frame {
        let mut body = signed_body(
            &Keys::generate(),
            &serde_json::json!({
                "action": "preview",
                "model_id": model_id,
                "path": path,
                "nonce": a_fresh_nonce(),
                "issued_at": proto::frame::now_ms(),
                "scripts": true,
            }),
        );
        body["device_id"] = serde_json::json!(NAMED);
        Frame {
            body: Some(body),
            ..preview_frame(model_id, path)
        }
    }

    fn deliver_and_settle(cp: &TestCp, frame: Frame) {
        cp.deliver(TunToCp::Inbound {
            device_id: ASKED.to_string(),
            frame,
        })
        .unwrap();
        assert!(
            cp.wait_for_inbound_workers(),
            "an inbound worker was still running ten seconds after the frame was delivered"
        );
    }

    /// Every mint the daemon announced, in order.
    fn mints(cp: &TestCp) -> Vec<(String, String, String)> {
        cp.sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::PreviewMinted {
                    device_id,
                    token,
                    kind,
                    ..
                } => Some((device_id, token, kind)),
                _ => None,
            })
            .collect()
    }

    /// A page mints nothing, whatever it is named and whatever was signed
    /// beside it, and a PDF mints as a PDF whether or not an older app's
    /// `scripts` flag rode in the signature.
    #[test]
    fn a_page_mints_nothing_and_an_older_apps_scripts_flag_changes_nothing() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");
        // The same directory `session_with_a_document` writes `doc.pdf` into —
        // it is the record's own `dir`.
        let work = cp.dir.path().join("work");
        let page = b"<!doctype html><p>a resident wrote this</p>";
        std::fs::write(work.join("page.html"), page).unwrap();
        std::fs::write(work.join("page.pdf"), page).unwrap();

        deliver_and_settle(&cp, preview_frame("m1", "page.html"));
        deliver_and_settle(&cp, scripted_preview_frame("m1", "page.html"));
        deliver_and_settle(&cp, preview_frame("m1", "page.pdf"));
        deliver_and_settle(&cp, scripted_preview_frame("m1", "page.pdf"));
        assert!(mints(&cp).is_empty(), "the link carried {:?}", cp.sent());

        deliver_and_settle(&cp, preview_frame("m1", "doc.pdf"));
        deliver_and_settle(&cp, scripted_preview_frame("m1", "doc.pdf"));
        let kinds: Vec<String> = mints(&cp).into_iter().map(|(_, _, kind)| kind).collect();
        assert_eq!(kinds, ["pdf", "pdf"], "the link carried {:?}", cp.sent());
    }

    /// `Direct`'s rule, the same one `notify`'s whole unsigned exemption rests
    /// on: a device that could name the recipient could choose who receives a
    /// capability. Here it is at its sharpest — the answer is not a copy of a
    /// file but a **key** to one, redeemable on a plain GET by whoever holds
    /// it.
    ///
    /// The frame carries `device_id: "phone-b"` in its body, outside the
    /// signature, and the mint goes to the session that asked regardless.
    #[test]
    fn a_mint_is_answered_to_the_session_that_asked_and_not_to_a_named_device() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");

        deliver_and_settle(&cp, preview_frame("m1", "doc.pdf"));

        let mints = mints(&cp);
        assert_eq!(mints.len(), 1, "the link carried {:?}", cp.sent());
        let (device_id, token, kind) = mints.into_iter().next().unwrap();
        assert_eq!(
            device_id, ASKED,
            "a body named the recipient of a capability"
        );
        assert_eq!(kind, "pdf");

        // The token is worth what it claims: the descriptor it redeems is the
        // file that was asked about.
        // The handoff crosses a socket on another thread.
        let held = proto::testing::wait("a descriptor under the announced token", || {
            Ok(tunnel.store.redeem(&token))
        });
        let mut got = Vec::new();
        std::io::Read::read_to_end(&mut held.into_reader(), &mut got).unwrap();
        assert_eq!(got, DOCUMENT);
    }

    /// The token is 32 bytes of OS randomness, hex — and two mints do not
    /// repeat. A capability is guessable exactly as far as this is not.
    #[test]
    fn a_token_is_thirty_two_random_bytes_and_never_the_same_twice() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");

        deliver_and_settle(&cp, preview_frame("m1", "doc.pdf"));
        deliver_and_settle(&cp, preview_frame("m1", "doc.pdf"));

        let tokens: Vec<String> = mints(&cp).into_iter().map(|(_, token, _)| token).collect();
        assert_eq!(tokens.len(), 2);
        for token in &tokens {
            assert_eq!(token.len(), 64, "a token is 32 bytes, hex: {token}");
            assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        }
        assert_ne!(tokens[0], tokens[1], "two mints produced one token");
    }

    /// A file that will not be previewed mints nothing. A token announced for
    /// a descriptor that was never handed over is a URL that answers with
    /// nothing and cannot say why.
    #[test]
    fn a_file_that_cannot_be_previewed_mints_no_token() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");

        deliver_and_settle(&cp, preview_frame("m1", "../outside.html"));

        assert!(mints(&cp).is_empty(), "the link carried {:?}", cp.sent());
    }

    /// A signed payload for another action does not mint a preview. The
    /// frame's kind is outside the signature, so this is the envelope claiming
    /// something the operator did not authorise.
    #[test]
    fn a_payload_signed_for_another_action_mints_nothing() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");

        let body = signed_body(
            &Keys::generate(),
            &serde_json::json!({
                "action": "stop", "model_id": "m1", "nonce": "p-1",
                "issued_at": proto::frame::now_ms(),
            }),
        );
        let frame = Frame {
            body: Some(body),
            ..preview_frame("m1", "doc.pdf")
        };
        deliver_and_settle(&cp, frame);

        assert!(mints(&cp).is_empty(), "the link carried {:?}", cp.sent());
    }

    /// The nonce signed inside a frame `preview_frame` built.
    fn signed_nonce(frame: &Frame) -> String {
        let payload = frame.body.as_ref().unwrap()["payload"].as_str().unwrap();
        serde_json::from_str::<serde_json::Value>(payload).unwrap()["nonce"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Every `request_refused` the link carried, as `(device, command, nonce)`.
    fn refusals(cp: &TestCp) -> Vec<(String, String, String)> {
        use proto::payload::ServerPayload as _;
        cp.sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::Direct { device_id, frame }
                    if frame.kind == proto::payload::REQUEST_REFUSED =>
                {
                    let body =
                        proto::payload::RequestRefused::from_body(frame.body.as_ref()?).ok()?;
                    Some((device_id, body.command, body.nonce))
                }
                _ => None,
            })
            .collect()
    }

    /// A preview the server cannot start, because every worker is taken, is
    /// answered at once to the device that asked, by its nonce, rather than
    /// left for the phone's deadline to speak.
    #[test]
    fn a_preview_with_no_worker_free_is_refused_to_its_device() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");
        let held = tunel_cp::testing::hold_all_worker_slots(&cp.cp);

        let frame = preview_frame("m1", "doc.pdf");
        let nonce = signed_nonce(&frame);
        cp.deliver(TunToCp::Inbound {
            device_id: ASKED.to_string(),
            frame,
        })
        .unwrap();

        assert_eq!(
            refusals(&cp),
            [(ASKED.to_string(), "preview".to_string(), nonce)],
            "the link carried {:?}",
            cp.sent()
        );
        assert!(mints(&cp).is_empty());
        drop(held);
    }

    /// A server with no handoff socket previews nothing, and says so to the
    /// device that asked instead of leaving it waiting.
    #[test]
    fn a_preview_on_a_server_with_no_handoff_socket_is_refused_to_its_device() {
        let cp = CpBuilder::new_temp_with(|b| b.preview_socket(None));
        cp.collect_link();
        session_with_a_document(&cp, "m1");

        let frame = preview_frame("m1", "doc.pdf");
        let nonce = signed_nonce(&frame);
        deliver_and_settle(&cp, frame);

        assert_eq!(
            refusals(&cp),
            [(ASKED.to_string(), "preview".to_string(), nonce)],
            "the link carried {:?}",
            cp.sent()
        );
        assert!(mints(&cp).is_empty());
    }

    /// The handoff socket, inside the control plane's own temporary
    /// directory — which is where every other socket a test binds lives, so
    /// two tests running at once do not collide and nothing survives the
    /// directory being removed.
    fn with_a_preview_socket(b: CpBuilder) -> CpBuilder {
        let sock = b.config().store_dir.with_file_name("preview.sock");
        b.preview_socket(Some(sock))
    }
}

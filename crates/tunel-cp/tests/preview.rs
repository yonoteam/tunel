//! Test capability minting through the dispatcher's `preview` arm: it decides
//! which device receives file access. File validation tests call the pure path
//! functions directly.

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

/// The helper writes a sparse file to test the size limit without writing its
/// full contents. The PDF signature prevents a kind refusal from obscuring the
/// size result.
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

/// Check `verify` directly as well as through `open_preview`, because `verify`
/// decides the file kind. A `.pdf` extension cannot substitute for a signature.
#[test]
fn a_pdf_named_file_holding_html_is_not_previewable() {
    let d = tempdir();
    write(
        d.path().join("notreally.pdf"),
        b"<html><body>hi</body></html>",
    );
    write(d.path().join("real.pdf"), b"%PDF-1.7\n1 0 obj");
    write(d.path().join("empty.pdf"), b"");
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

// Containment uses the shared `resolve_within` interpreter.
#[test]
fn a_path_outside_the_root_is_refused() {
    let d = tempdir();
    assert!(open_preview(d.path(), "../../etc/passwd").is_err());
}

// A symlink swap after resolution could redirect the preview to any readable
// file. Check the opened descriptor against the root before serving it.
// Call `resolve`, `open` and `verify` separately to insert the swap at the race
// boundary, which callers of `open_preview` cannot interrupt.
fn swap_for_symlink_after_resolve(
    root: &Path,
    rel: &str,
    target: PathBuf,
) -> Result<VerifiedPreview, PreviewRefusal> {
    let resolved = resolve(root, rel)?;
    std::fs::remove_file(&resolved).unwrap();
    std::os::unix::fs::symlink(&target, &resolved).unwrap();
    let file = open(&resolved)?;
    verify(file, root)
}

/// Control for the swap test: the separate validation steps must accept an
/// unchanged file.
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
    // Require `NotFound`: `TooLarge` or `NotAFile` would also satisfy `is_err()`
    // without proving the descriptor containment check ran.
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

/// Both the receiving daemon and the phone require lowercase `pdf`.
#[test]
fn a_kind_is_spelled_the_way_the_wire_spells_it() {
    assert_eq!(PreviewKind::Pdf.as_str(), "pdf");
    assert_eq!(PreviewKind::Pdf.as_str(), proto::payload::PREVIEW_KIND_PDF);
}

/// The reader must enforce the verified length even if the route adds no bound.
#[test]
fn what_is_handed_over_reads_no_further_than_the_length_verified() {
    use std::io::Read;
    let d = tempdir();
    write(d.path().join("doc.pdf"), b"%PDF-1.7 a short document");
    let ok = open_preview(d.path(), "doc.pdf").expect("openable");
    let len = ok.len();
    let mut reader = ok.into_reader();
    // A resident may append to its file after preview verification.
    let mut grown = std::fs::OpenOptions::new()
        .append(true)
        .open(d.path().join("doc.pdf"))
        .unwrap();
    std::io::Write::write_all(&mut grown, &vec![b'x'; 4096]).unwrap();
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    assert_eq!(out.len() as u64, len);
}

mod minting {
    use std::path::Path;

    use proto::frame::{Frame, PROTO_V};
    use proto::identity::{signed_body, Keys};
    use proto::link::{CpToTun, TunToCp};
    use tunel_cp::launcher::unit_for;
    use tunel_cp::registry::{Registry, ResidentRecord, ResidentState};
    use tunel_cp::testing::{CpBuilder, TestCp};
    use tunneld::preview::{Clock, TokenStore};

    const ASKED: &str = "phone-a";

    /// An untrusted body names this recipient instead of the requesting device.
    const NAMED: &str = "phone-b";

    const DOCUMENT: &[u8] = b"%PDF-1.7 a document a resident wrote";

    /// The fixture uses `tunneld`'s listener so redemption proves the
    /// descriptor arrived. A stand-in could accept the connection and discard
    /// its ancillary data, allowing mint assertions to pass without delivering
    /// the file.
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

    /// Insert directly into the registry to test previewing independently of
    /// resident launch.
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

    /// Distinct nonces prevent replay rejection from invalidating the test
    /// that two mint requests produce different tokens.
    fn a_fresh_nonce() -> String {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!(
            "p-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        )
    }

    // Add an unsigned `device_id` to test that a body cannot select the
    // recipient of a preview capability.
    fn preview_frame(model_id: &str, path: &str) -> Frame {
        let mut body = signed_body(
            &Keys::generate(),
            &serde_json::json!({
                "action": "preview",
                "model_id": model_id,
                "path": path,
                "nonce": a_fresh_nonce(),
                // A missing timestamp would produce `stale` before minting.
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

    /// Older apps include `scripts` in the signed payload, so accepting that
    /// field remains necessary for compatibility.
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

    /// The compatibility field `scripts` must neither enable HTML previews nor
    /// prevent PDF previews.
    #[test]
    fn a_page_mints_nothing_and_an_older_apps_scripts_flag_changes_nothing() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");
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

    /// Route capabilities by the authenticated session, as `Direct` and
    /// unsigned `notify` require. Anyone with the token can redeem it by GET,
    /// so the unsigned body field `device_id` must not choose its recipient.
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

        // Descriptor handoff runs on another thread, so wait for redemption
        // before checking that the token serves the requested file.
        let held = proto::testing::wait("a descriptor under the announced token", || {
            Ok(tunnel.store.redeem(&token))
        });
        let mut got = Vec::new();
        std::io::Read::read_to_end(&mut held.into_reader(), &mut got).unwrap();
        assert_eq!(got, DOCUMENT);
    }

    /// Check token width and distinctness. Unpredictability also depends on
    /// the mint using OS randomness, which these assertions do not measure.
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

    /// The daemon announces no token when no descriptor can be handed over: its
    /// URL would fail without explaining the preview refusal.
    #[test]
    fn a_file_that_cannot_be_previewed_mints_no_token() {
        let cp = CpBuilder::new_temp_with(with_a_preview_socket);
        cp.collect_link();
        let _tunnel = Tunnel::listening_on(&cp.cfg.preview_socket.clone().unwrap());
        session_with_a_document(&cp, "m1");

        deliver_and_settle(&cp, preview_frame("m1", "../outside.html"));

        assert!(mints(&cp).is_empty(), "the link carried {:?}", cp.sent());
    }

    /// The frame kind is unsigned, so minting must require the signed action
    /// to authorize a preview.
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

    fn signed_nonce(frame: &Frame) -> String {
        let payload = frame.body.as_ref().unwrap()["payload"].as_str().unwrap();
        serde_json::from_str::<serde_json::Value>(payload).unwrap()["nonce"]
            .as_str()
            .unwrap()
            .to_string()
    }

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

    /// Worker exhaustion must produce a nonce-correlated refusal immediately,
    /// so the requesting device need not wait for its deadline.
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

    /// An absent handoff socket must produce a refusal to the requesting
    /// device so it can end the pending preview.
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

    #[test]
    fn a_refused_preview_is_answered_with_its_cause_then_refused() {
        for (case, path, reason) in [
            ("missing", "gone.pdf", "not_found"),
            ("directory", "folder", "not_a_file"),
            ("large", "large.pdf", "too_large"),
            ("text", "text.pdf", "not_previewable"),
            ("root", "doc.pdf", "unavailable"),
            ("socket", "doc.pdf", "unavailable"),
            ("absent-socket", "doc.pdf", "unavailable"),
            ("busy", "doc.pdf", "unavailable"),
        ] {
            for correlated in [true, false] {
                let cp = CpBuilder::new_temp_with(|b| {
                    if case == "absent-socket" {
                        b.preview_socket(None)
                    } else {
                        with_a_preview_socket(b)
                    }
                });
                cp.collect_link();
                session_with_a_document(&cp, "m1");
                let work = cp.dir.path().join("work");
                std::fs::create_dir(work.join("folder")).unwrap();
                std::fs::write(work.join("text.pdf"), b"plain text").unwrap();
                super::write_of_len(work.join("large.pdf"), super::PREVIEW_MAX_BYTES + 1);
                let held = if case == "busy" {
                    Some(tunel_cp::testing::hold_all_worker_slots(&cp.cp))
                } else {
                    None
                };
                let model = if case == "root" {
                    "missing-resident"
                } else {
                    "m1"
                };
                let nonce = a_fresh_nonce();
                let mut payload = serde_json::json!({
                    "action": "preview", "model_id": model, "path": path,
                    "issued_at": proto::frame::now_ms(),
                });
                if correlated {
                    payload["nonce"] = nonce.clone().into();
                }
                let frame = Frame {
                    body: Some(signed_body(&Keys::generate(), &payload)),
                    ..preview_frame(model, path)
                };
                if case == "busy" {
                    cp.deliver(TunToCp::Inbound {
                        device_id: ASKED.into(),
                        frame,
                    })
                    .unwrap();
                } else {
                    deliver_and_settle(&cp, frame);
                }
                let direct: Vec<_> = cp
                    .sent()
                    .into_iter()
                    .filter_map(|msg| match msg {
                        CpToTun::Direct { device_id, frame } => Some((device_id, frame)),
                        _ => None,
                    })
                    .collect();
                if correlated {
                    assert_eq!(direct.len(), 2, "{case}: {:?}", cp.sent());
                    assert_eq!(direct[0].0, ASKED);
                    assert_eq!(direct[0].1.kind, "preview_refused", "{case}");
                    assert_eq!(
                        direct[0].1.body,
                        Some(serde_json::json!({"nonce": nonce, "reason": reason})),
                        "{case}"
                    );
                    assert_eq!(direct[1].0, ASKED);
                    assert_eq!(direct[1].1.kind, "request_refused", "{case}");
                    assert_eq!(
                        direct[1].1.body,
                        Some(serde_json::json!({"nonce": nonce, "command": "preview"})),
                        "{case}"
                    );
                } else {
                    assert!(direct.is_empty(), "nonce-less {case}: {direct:?}");
                }
                assert!(mints(&cp).is_empty());
                drop(held);
            }
        }
    }

    /// The helper places sockets in each test's temporary directory to avoid
    /// collisions between tests and include sockets in directory cleanup.
    fn with_a_preview_socket(b: CpBuilder) -> CpBuilder {
        let sock = b.config().store_dir.with_file_name("preview.sock");
        b.preview_socket(Some(sock))
    }
}

//! The pairing session's guards, each on its own, without a socket.

use proto::wire::PairRefusal;
use std::net::IpAddr;
use std::time::{Duration, Instant};
use tunneld::pairing_session::{
    ApproveOutcome, CloseOutcome, Decision, OpenRefusal, PairingSessions, Request, Submitted,
    Ticket, APPROVAL_TRIES, PAIR_REQUEST_LIMIT,
};
use tunneld::registry::Device;

const SUBNET: &str = "10.7.0";
const TTL: Duration = Duration::from_secs(300);

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

fn peer() -> IpAddr {
    ip("10.7.0.5")
}

fn request(code: &str) -> Request {
    Request {
        noise_pub: vec![7; 32],
        sign_pub: "ab".repeat(32),
        code: code.into(),
    }
}

fn other_request(code: &str) -> Request {
    Request {
        noise_pub: vec![9; 32],
        sign_pub: "cd".repeat(32),
        code: code.into(),
    }
}

fn device(name: &str, req: &Request) -> Device {
    Device {
        device_id: req.sign_pub.clone(),
        name: name.into(),
        noise_pub: hex::encode(&req.noise_pub),
        sign_pub: req.sign_pub.clone(),
        enrolled_at: 0,
        push_subscription: None,
        push_failures: 0,
        notify_models: Default::default(),
        last_ip: None,
        last_seen_at: 0,
    }
}

fn opened(now: Instant) -> (PairingSessions, String, Option<u64>) {
    let s = PairingSessions::default();
    let id = s.open(peer(), "iPad", TTL, SUBNET, now).unwrap();
    let generation = s.generation(now);
    assert!(generation.is_some());
    (s, id, generation)
}

fn submit(
    s: &PairingSessions,
    g: Option<u64>,
    from: IpAddr,
    req: Request,
) -> Result<Ticket, PairRefusal> {
    match s.submit(g, from, false, req, Instant::now())? {
        Submitted::Waiting(ticket) => Ok(ticket),
        Submitted::AlreadyPaired(d) => panic!("unexpectedly already paired as {}", d.device_id),
    }
}

fn approve(s: &PairingSessions, id: &str, code: &str) -> ApproveOutcome {
    s.approve(id, code, Instant::now(), |name, req, _| {
        Ok(device(name, req))
    })
}

/// Poll once without waiting because the test has already executed the decision-producing
/// operation.
fn decided(ticket: &mut Ticket) -> Option<Decision> {
    futures_now(ticket.decision())
}

fn futures_now<F: std::future::Future>(f: F) -> Option<F::Output> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        tokio::select! {
            biased;
            out = f => Some(out),
            () = std::future::ready(()) => None,
        }
    })
}

#[test]
fn a_request_with_no_session_open_is_refused_no_session() {
    let s = PairingSessions::default();
    assert_eq!(s.generation(Instant::now()), None);
    let refused = submit(&s, None, peer(), request("482913")).err();
    assert_eq!(refused, Some(PairRefusal::NoSession));
}

#[test]
fn another_tunnel_peer_is_refused_wrong_peer_and_spends_nothing() {
    let (s, _, g) = opened(Instant::now());
    for _ in 0..PAIR_REQUEST_LIMIT + 2 {
        assert_eq!(
            submit(&s, g, ip("10.7.0.9"), request("111111")).err(),
            Some(PairRefusal::WrongPeer)
        );
    }
    assert_eq!(s.snapshot().unwrap().submissions, 0);
    assert!(submit(&s, g, peer(), request("482913")).is_ok());
}

#[test]
fn a_host_process_is_refused_wrong_peer_without_the_test_seam() {
    let (s, _, g) = opened(Instant::now());
    for host in ["10.7.0.1", "127.0.0.1", "::1"] {
        assert_eq!(
            submit(&s, g, ip(host), request("482913")).err(),
            Some(PairRefusal::WrongPeer),
            "{host} was taken for the session's peer"
        );
    }
    // The explicit test override accepts loopback, but never the server’s own tunnel
    // address.
    assert_eq!(
        s.submit(g, ip("10.7.0.1"), true, request("482913"), Instant::now())
            .err(),
        Some(PairRefusal::WrongPeer)
    );
    assert!(s
        .submit(g, ip("127.0.0.1"), true, request("482913"), Instant::now())
        .is_ok());
}

#[test]
fn the_peer_written_as_ipv6_mapped_is_the_same_peer() {
    let (s, _, g) = opened(Instant::now());
    assert!(submit(&s, g, ip("::ffff:10.7.0.5"), request("482913")).is_ok());
}

#[test]
fn a_second_different_request_is_refused_busy_and_the_first_keeps_its_place() {
    let (s, id, g) = opened(Instant::now());
    let _first = submit(&s, g, peer(), request("482913")).unwrap();
    assert_eq!(
        submit(&s, g, peer(), other_request("000000")).err(),
        Some(PairRefusal::Busy)
    );
    assert_eq!(
        submit(&s, g, peer(), request("999999")).err(),
        Some(PairRefusal::Busy),
        "the same keys with a different code are a different request"
    );
    assert_eq!(
        approve(&s, &id, "482913"),
        ApproveOutcome::Paired {
            device_id: "ab".repeat(32)
        }
    );
}

#[test]
fn submissions_stop_at_the_limit() {
    let (s, _, g) = opened(Instant::now());
    for n in 0..PAIR_REQUEST_LIMIT {
        drop(submit(&s, g, peer(), request(&format!("{n:06}"))).unwrap());
    }
    assert_eq!(
        submit(&s, g, peer(), request("482913")).err(),
        Some(PairRefusal::Limit)
    );
}

#[test]
fn three_wrong_codes_close_the_session_and_void_the_request() {
    let (s, id, g) = opened(Instant::now());
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    for left in (0..APPROVAL_TRIES).rev() {
        assert_eq!(
            approve(&s, &id, "000000"),
            ApproveOutcome::WrongCode { tries_left: left }
        );
    }
    assert!(s.snapshot().is_none(), "the session outlived its tries");
    assert!(matches!(
        decided(&mut ticket),
        Some(Decision::Refused(PairRefusal::Expired))
    ));
    assert_eq!(approve(&s, &id, "482913"), ApproveOutcome::NoSession);
}

#[test]
fn the_code_is_compared_exactly() {
    for near in ["482913 ", " 482913", "0482913", "48291", "482914", ""] {
        let (s, id, g) = opened(Instant::now());
        let _t = submit(&s, g, peer(), request("482913")).unwrap();
        assert!(
            matches!(approve(&s, &id, near), ApproveOutcome::WrongCode { .. }),
            "{near:?} was accepted"
        );
    }
}

#[test]
fn an_approval_is_used_once_and_the_waiter_is_told() {
    let (s, id, g) = opened(Instant::now());
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    let mut enrolments = 0;
    let first = s.approve(&id, "482913", Instant::now(), |name, req, _| {
        enrolments += 1;
        assert_eq!(name, "iPad", "enrolled under the session's name");
        Ok(device(name, req))
    });
    assert!(matches!(first, ApproveOutcome::Paired { .. }));
    match decided(&mut ticket) {
        Some(Decision::Paired(d)) => assert_eq!(d.name, "iPad"),
        other => panic!("the waiter was not told: {other:?}"),
    }
    assert_eq!(approve(&s, &id, "482913"), ApproveOutcome::NoSession);
    assert_eq!(enrolments, 1);
    assert_eq!(
        submit(&s, g, peer(), other_request("123456")).err(),
        Some(PairRefusal::Expired)
    );
}

#[test]
fn a_request_from_a_previous_session_does_not_enter_a_reopened_one() {
    let now = Instant::now();
    let (s, id, old) = opened(now);
    assert_eq!(s.close(&id), CloseOutcome::Cancelled);
    s.open(peer(), "iPad", TTL, SUBNET, now).unwrap();
    assert_eq!(
        submit(&s, old, peer(), request("482913")).err(),
        Some(PairRefusal::Expired)
    );
    assert_eq!(s.snapshot().unwrap().submissions, 0);
}

#[test]
fn a_ticket_from_a_previous_session_does_not_withdraw_a_newer_request() {
    let now = Instant::now();
    let (s, id, old) = opened(now);
    let stale = submit(&s, old, peer(), request("111111")).unwrap();
    s.close(&id);
    s.open(peer(), "iPad", TTL, SUBNET, now).unwrap();
    let g = s.generation(now);
    let _fresh = submit(&s, g, peer(), request("482913")).unwrap();
    drop(stale);
    assert!(
        s.snapshot().unwrap().pending,
        "an old ticket withdrew a new request"
    );
}

#[test]
fn a_closed_connection_withdraws_its_request_so_a_reload_can_submit() {
    let (s, id, g) = opened(Instant::now());
    let first = submit(&s, g, peer(), request("111111")).unwrap();
    drop(first);
    assert!(!s.snapshot().unwrap().pending);
    let _again = submit(&s, g, peer(), request("482913")).unwrap();
    assert!(matches!(
        approve(&s, &id, "482913"),
        ApproveOutcome::Paired { .. }
    ));
}

#[test]
fn close_and_approve_each_report_the_outcome_that_won() {
    // Closing after approval returns `CloseOutcome::AlreadyPaired` and preserves enrolment.
    let (s, id, g) = opened(Instant::now());
    let _t = submit(&s, g, peer(), request("482913")).unwrap();
    assert!(matches!(
        approve(&s, &id, "482913"),
        ApproveOutcome::Paired { .. }
    ));
    assert_eq!(
        s.close(&id),
        CloseOutcome::AlreadyPaired {
            device_id: "ab".repeat(32)
        }
    );
    assert!(matches!(s.close(&id), CloseOutcome::AlreadyPaired { .. }));

    // Approving after closure returns `ApproveOutcome::NoSession` without enrolment, and
    // the waiter receives `PairRefusal::Expired`.
    let (s, id, g) = opened(Instant::now());
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    assert_eq!(s.close(&id), CloseOutcome::Cancelled);
    assert!(matches!(
        decided(&mut ticket),
        Some(Decision::Refused(PairRefusal::Expired))
    ));
    let mut enrolled = false;
    let late = s.approve(&id, "482913", Instant::now(), |name, req, _| {
        enrolled = true;
        Ok(device(name, req))
    });
    assert_eq!(late, ApproveOutcome::NoSession);
    assert!(!enrolled);
}

#[test]
fn a_session_past_its_time_is_over_and_ends_its_waiter() {
    let now = Instant::now();
    let (s, id, g) = opened(now);
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    let later = now + TTL;
    assert_eq!(s.generation(later), None);
    assert!(matches!(
        decided(&mut ticket),
        Some(Decision::Refused(PairRefusal::Expired))
    ));
    assert_eq!(
        s.approve(&id, "482913", later, |n, r, _| Ok(device(n, r))),
        ApproveOutcome::NoSession
    );
}

#[test]
fn an_enrolment_the_registry_refuses_consumes_the_request() {
    let (s, id, g) = opened(Instant::now());
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    let out = s.approve(&id, "482913", Instant::now(), |_, _, _| {
        anyhow::bail!("enrollment conflict")
    });
    assert!(matches!(out, ApproveOutcome::EnrolFailed(_)));
    assert!(matches!(
        decided(&mut ticket),
        Some(Decision::Refused(PairRefusal::Expired))
    ));
}

#[test]
fn one_session_at_a_time_and_open_checks_what_it_is_given() {
    let now = Instant::now();
    let (s, id, _) = opened(now);
    assert_eq!(
        s.open(ip("10.7.0.6"), "x", TTL, SUBNET, now).err(),
        Some(OpenRefusal::Busy)
    );
    s.close(&id);
    for bad in [
        "10.7.0.1",
        "10.7.0.0",
        "10.7.0.255",
        "10.8.0.5",
        "127.0.0.1",
    ] {
        assert_eq!(
            s.open(ip(bad), "x", TTL, SUBNET, now).err(),
            Some(OpenRefusal::BadPeer),
            "{bad}"
        );
    }
    assert_eq!(
        s.open(peer(), "   ", TTL, SUBNET, now).err(),
        Some(OpenRefusal::BadName)
    );
    assert_eq!(
        s.open(peer(), &"x".repeat(33), TTL, SUBNET, now).err(),
        Some(OpenRefusal::BadName)
    );
    assert_eq!(
        s.open(peer(), "x", Duration::ZERO, SUBNET, now).err(),
        Some(OpenRefusal::BadTtl)
    );
    // An expired session must release capacity for the next open.
    s.open(peer(), "x", TTL, SUBNET, now).unwrap();
    assert!(s.open(peer(), "y", TTL, SUBNET, now + TTL).is_ok());
}

/// If approval precedes withdrawal at the phone’s deadline, return the already-sent
/// `Decision::Paired` rather than losing the completed enrolment.
#[test]
fn a_withdrawal_after_an_approval_still_yields_paired() {
    let (s, id, g) = opened(Instant::now());
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    assert!(matches!(
        approve(&s, &id, "482913"),
        ApproveOutcome::Paired { .. }
    ));
    match ticket.withdraw() {
        Some(Decision::Paired(d)) => assert_eq!(d.device_id, "ab".repeat(32)),
        other => panic!("the approval was lost: {other:?}"),
    }
}

/// Withdrawal before a decision frees the request slot. A subsequent approval must return
/// `ApproveOutcome::NoRequest`.
#[test]
fn a_withdrawal_before_any_decision_frees_the_request() {
    let (s, id, g) = opened(Instant::now());
    let mut ticket = submit(&s, g, peer(), request("482913")).unwrap();
    assert!(ticket.withdraw().is_none());
    assert!(!s.snapshot().unwrap().pending);
    assert_eq!(approve(&s, &id, "482913"), ApproveOutcome::NoRequest);
}

/// A retry from the session peer with the paired keys returns `Submitted::AlreadyPaired`.
/// Different keys or a different peer must not recover that enrolment.
#[test]
fn the_paired_keys_asking_again_from_the_peer_are_told_paired() {
    let now = Instant::now();
    let (s, id, g) = opened(now);
    drop(submit(&s, g, peer(), request("482913")).unwrap());
    let _t = submit(&s, g, peer(), request("482913")).unwrap();
    assert!(matches!(
        approve(&s, &id, "482913"),
        ApproveOutcome::Paired { .. }
    ));
    let g = s.generation(now);
    match s.submit(g, peer(), false, request("777777"), now) {
        Ok(Submitted::AlreadyPaired(d)) => assert_eq!(d.device_id, "ab".repeat(32)),
        other => panic!("the paired phone was not told: {other:?}"),
    }
    assert_eq!(
        s.submit(g, peer(), false, other_request("777777"), now)
            .err()
            .map(|e| e.as_wire()),
        Some("expired"),
        "other keys were told they paired"
    );
    assert_eq!(
        s.submit(g, ip("10.7.0.9"), false, request("777777"), now)
            .err()
            .map(|e| e.as_wire()),
        Some("wrong_peer"),
        "another peer was told it paired"
    );
}

/// Validate the peer before session generation or pairing state. A different address must
/// receive `PairRefusal::WrongPeer` even after approval or with a stale or absent
/// generation.
#[test]
fn a_non_peer_reads_wrong_peer_whatever_state_the_session_is_in() {
    let now = Instant::now();
    let (s, id, old) = opened(now);
    let stranger = ip("10.7.0.9");
    for arrived in [None, old, Some(9_999)] {
        assert_eq!(
            s.submit(arrived, stranger, false, request("1"), now).err(),
            Some(PairRefusal::WrongPeer),
            "{arrived:?}"
        );
    }
    let _t = submit(&s, old, peer(), request("482913")).unwrap();
    approve(&s, &id, "482913");
    assert_eq!(
        s.submit(old, stranger, false, request("482913"), now).err(),
        Some(PairRefusal::WrongPeer)
    );
}

/// The session allows `Submitted::AlreadyPaired` retries only within the original
/// session lifetime, even while completed session state remains available for desk
/// closure.
#[test]
fn the_backstop_ends_at_the_sessions_deadline() {
    let now = Instant::now();
    let (s, id, g) = opened(now);
    let _t = submit(&s, g, peer(), request("482913")).unwrap();
    assert!(matches!(
        approve(&s, &id, "482913"),
        ApproveOutcome::Paired { .. }
    ));
    let late = now + TTL;
    assert_eq!(
        s.submit(s.generation(late), peer(), false, request("777777"), late)
            .err(),
        Some(PairRefusal::Expired)
    );
    assert!(matches!(s.close(&id), CloseOutcome::AlreadyPaired { .. }));
}

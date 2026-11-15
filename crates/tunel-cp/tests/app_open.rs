//! Opening, checking and stopping an app, driven through the dispatcher the
//! way `tunneld`'s messages arrive.
//!
//! The launcher is a fake whose "app" is a `TcpListener` this file runs on the
//! app's real loopback port, answering whatever a test says its first page
//! answers. The supervisor's clock is injected, so a grace or a deadline is
//! passed by moving it, never by waiting it out. Each test reserves its own
//! slot of public ports (and so of loopback ports, `APP_LOOPBACK_OFFSET`
//! above), below the kernel's ephemeral range and apart from every other test
//! here, because nextest runs them side by side.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Barrier, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use proto::app::{loopback_port, AppRefusal};
use proto::frame::{Frame, PROTO_V};
use proto::identity::{signed_body, Keys};
use proto::link::{CpToTun, TunToCp};
use proto::testing::wait;
use tunel_cp::app::launch::{unit_for_port, AppLaunch, AppLauncher, SystemdAppLauncher};
use tunel_cp::app::manifest::AppKind;
use tunel_cp::app::supervisor::{
    app_control_paths, Clock, APP_DISCONNECT_GRACE, APP_READY_DEADLINE, UPDATER_STAGE_SOCKET,
};
use tunel_cp::registry::ResidentState;
use tunel_cp::testing::{before_app_open, register_resident_in, tick_apps, CpBuilder, TestCp};

const TUNEL_ORIGIN: &str = "https://10.7.0.1:8443";
const DEVICE: &str = "dev-1";
const MODEL: &str = "proj-apps";

// ------------------------------------------------------------------ the app

type Responder = Arc<dyn Fn(&str) -> String + Send + Sync>;

fn answer(response: &'static str) -> Responder {
    Arc::new(move |_| response.to_string())
}

fn ok_page() -> Responder {
    answer("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
}

/// One listening "app", on the loopback port the supervisor gave it.
struct FakeApp {
    stop: Arc<AtomicBool>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl FakeApp {
    fn serve(port: u16, respond: Responder, heads: Arc<Mutex<Vec<String>>>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("bind the fake app");
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                if head.is_empty() {
                    // A readiness probe: it connects and leaves.
                    continue;
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                heads.lock().unwrap().push(head.clone());
                let _ = stream.write_all(respond(&head).as_bytes());
            }
        });
        Self {
            stop,
            port,
            thread: Some(thread),
        }
    }

    /// Closes the listener, and returns once its port is free again.
    fn halt(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Clone)]
enum Behaviour {
    Serve(Responder),
    /// Runs, and never listens.
    NeverListen,
    /// Exits as soon as it starts.
    ExitAtOnce,
    /// Runs, and listens only once the test calls `release_listening`.
    ListenWhenReleased(Responder),
}

struct FakeState {
    behaviour: Behaviour,
    /// Running units, with their listener if they have one yet.
    running: HashMap<String, Option<FakeApp>>,
    starts: Vec<AppLaunch>,
    stops: Vec<String>,
    /// `start:<unit>` and `stop:<unit>`, in order.
    events: Vec<String>,
    waiting_to_listen: Vec<(String, u16, Responder)>,
}

struct Fake {
    state: Mutex<FakeState>,
    heads: Arc<Mutex<Vec<String>>>,
    /// When set, the next stop blocks until this receives.
    hold_stop: Mutex<Option<mpsc::Receiver<()>>>,
    /// When set, the next stop panics, as a launcher bug would.
    panic_stop: AtomicBool,
    /// When set, the next `is_running` says it has arrived on the first
    /// barrier and waits on the second.
    hold_is_running: Mutex<Option<(Arc<Barrier>, Arc<Barrier>)>>,
}

impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                behaviour: Behaviour::Serve(ok_page()),
                running: HashMap::new(),
                starts: Vec::new(),
                stops: Vec::new(),
                events: Vec::new(),
                waiting_to_listen: Vec::new(),
            }),
            heads: Arc::new(Mutex::new(Vec::new())),
            hold_stop: Mutex::new(None),
            panic_stop: AtomicBool::new(false),
            hold_is_running: Mutex::new(None),
        })
    }

    fn behave(&self, b: Behaviour) {
        self.state.lock().unwrap().behaviour = b;
    }

    fn starts(&self) -> Vec<AppLaunch> {
        self.state.lock().unwrap().starts.clone()
    }

    fn stops(&self) -> Vec<String> {
        self.state.lock().unwrap().stops.clone()
    }

    fn events(&self) -> Vec<String> {
        self.state.lock().unwrap().events.clone()
    }

    fn running(&self) -> Vec<String> {
        let mut units: Vec<String> = self.state.lock().unwrap().running.keys().cloned().collect();
        units.sort();
        units
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }

    /// The app dies on its own, with no stop asked for.
    fn kill(&self, unit: &str) {
        let app = self.state.lock().unwrap().running.remove(unit).flatten();
        if let Some(app) = app {
            app.halt();
        }
    }

    /// A unit some earlier control plane left running.
    fn plant(&self, unit: &str) {
        self.state
            .lock()
            .unwrap()
            .running
            .insert(unit.to_string(), None);
    }

    fn release_listening(&self) {
        let mut st = self.state.lock().unwrap();
        for (unit, port, respond) in std::mem::take(&mut st.waiting_to_listen) {
            if st.running.contains_key(&unit) {
                let app = FakeApp::serve(port, respond, self.heads.clone());
                st.running.insert(unit, Some(app));
            }
        }
    }

    /// The next stop blocks until the returned sender sends.
    fn hold_next_stop(&self) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        *self.hold_stop.lock().unwrap() = Some(rx);
        tx
    }

    /// The next stop panics before it touches anything.
    fn panic_next_stop(&self) {
        self.panic_stop.store(true, Ordering::SeqCst);
    }

    /// The next `is_running` passes the first returned barrier on arrival and
    /// waits on the second before it answers.
    fn hold_next_is_running(&self) -> (Arc<Barrier>, Arc<Barrier>) {
        let arrived = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        *self.hold_is_running.lock().unwrap() = Some((arrived.clone(), release.clone()));
        (arrived, release)
    }
}

impl AppLauncher for Fake {
    fn start(&self, l: &AppLaunch) -> anyhow::Result<()> {
        let mut st = self.state.lock().unwrap();
        st.starts.push(l.clone());
        st.events.push(format!("start:{}", l.unit));
        match st.behaviour.clone() {
            Behaviour::Serve(respond) => {
                let app = FakeApp::serve(l.loopback_port, respond, self.heads.clone());
                st.running.insert(l.unit.clone(), Some(app));
            }
            Behaviour::NeverListen => {
                st.running.insert(l.unit.clone(), None);
            }
            Behaviour::ExitAtOnce => {}
            Behaviour::ListenWhenReleased(respond) => {
                st.running.insert(l.unit.clone(), None);
                st.waiting_to_listen
                    .push((l.unit.clone(), l.loopback_port, respond));
            }
        }
        Ok(())
    }

    fn stop(&self, unit: &str) -> anyhow::Result<()> {
        if self.panic_stop.swap(false, Ordering::SeqCst) {
            panic!("the fake launcher's stop of {unit} panicked, as the test asked");
        }
        let held = self.hold_stop.lock().unwrap().take();
        if let Some(rx) = held {
            let _ = rx.recv();
        }
        let app = {
            let mut st = self.state.lock().unwrap();
            st.stops.push(unit.to_string());
            st.events.push(format!("stop:{unit}"));
            st.running.remove(unit).flatten()
        };
        if let Some(app) = app {
            app.halt();
        }
        Ok(())
    }

    fn is_running(&self, unit: &str) -> bool {
        let held = self.hold_is_running.lock().unwrap().take();
        if let Some((arrived, release)) = held {
            arrived.wait();
            release.wait();
        }
        self.state.lock().unwrap().running.contains_key(unit)
    }

    fn running_units(&self) -> Vec<String> {
        self.running()
    }
}

// ------------------------------------------------------------------ the clock

struct ManualClock {
    base: Instant,
    offset_ms: AtomicU64,
}

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: Instant::now(),
            offset_ms: AtomicU64::new(0),
        })
    }

    fn advance(&self, by: Duration) {
        self.offset_ms
            .fetch_add(by.as_millis() as u64, Ordering::SeqCst);
    }

    fn clock(self: &Arc<Self>) -> Clock {
        let me = self.clone();
        Arc::new(move || me.base + Duration::from_millis(me.offset_ms.load(Ordering::SeqCst)))
    }
}

// ------------------------------------------------------------------ the stack

/// Public ports for test `slot`: four of them, never another test's.
fn ports_for(slot: u16) -> u16 {
    14000 + slot * 4
}

struct Harness {
    cp: TestCp,
    fake: Arc<Fake>,
    clock: Arc<ManualClock>,
    /// The first public port, which the first folder opened is given.
    base: u16,
}

fn harness(slot: u16) -> Harness {
    let fake = Fake::new();
    let clock = ManualClock::new();
    let base = ports_for(slot);
    let (launcher, c) = (fake.clone(), clock.clock());
    let cp = CpBuilder::new_temp_with(move |b| {
        b.app_launcher(launcher)
            .app_ports(base..=base + 3)
            .app_clock(c)
    });
    seed_work(&cp.cfg.registry_path, &cp.dir.path().join("work"));
    cp.collect_link();
    Harness {
        cp,
        fake,
        clock,
        base,
    }
}

/// A session whose working directory holds two static apps and a folder that
/// is not one.
fn seed_work(registry: &Path, work: &Path) {
    for app in ["app-a", "app-b"] {
        let dir = work.join(app);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("tunel-app.toml"),
            format!("name = \"{app}\"\n\n[static]\nentry = \"index.html\"\n"),
        )
        .unwrap();
        std::fs::write(dir.join("index.html"), "<p>hi</p>").unwrap();
    }
    std::fs::create_dir_all(work.join("plain")).unwrap();
    register_resident_in(registry, MODEL, ResidentState::Running, work);
}

fn fresh_nonce() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("o-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

fn control_frame(kind: &str, body: serde_json::Value) -> Frame {
    Frame {
        v: PROTO_V,
        channel: "control".into(),
        model_id: Some(MODEL.to_string()),
        seq: 0,
        ts: 0,
        kind: kind.into(),
        content_type: "application/json".into(),
        body: Some(body),
        blob_ref: None,
        part: None,
        parts: None,
    }
}

fn open_msg(conn: u64, path: &str, screen: &str) -> TunToCp {
    let body = signed_body(
        &Keys::generate(),
        &serde_json::json!({
            "action": "open_app",
            "model_id": MODEL,
            "path": path,
            "screen": screen,
            "nonce": fresh_nonce(),
            "issued_at": proto::frame::now_ms(),
        }),
    );
    TunToCp::OpenApp {
        device_id: DEVICE.into(),
        conn,
        frame: control_frame("open_app", body),
        tunel_origin: TUNEL_ORIGIN.into(),
    }
}

fn close_msg(conn: u64, path: &str, screen: &str) -> TunToCp {
    TunToCp::CloseApp {
        device_id: DEVICE.into(),
        conn,
        frame: control_frame(
            "close_app",
            serde_json::json!({ "model_id": MODEL, "path": path, "screen": screen }),
        ),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Answer {
    Ready { port: u16, started: bool, conn: u64 },
    Refused(AppRefusal),
}

impl Harness {
    fn unit(&self, nth: u16) -> String {
        unit_for_port(self.base + nth)
    }

    fn deliver(&self, msg: TunToCp) {
        self.cp.deliver(msg).unwrap();
    }

    fn open(&self, conn: u64, path: &str, screen: &str) {
        self.deliver(open_msg(conn, path, screen));
    }

    fn close(&self, path: &str, screen: &str) {
        self.deliver(close_msg(1, path, screen));
    }

    fn answers(&self) -> Vec<Answer> {
        self.cp
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::AppReady {
                    port,
                    started,
                    conn,
                    ..
                } => Some(Answer::Ready {
                    port,
                    started,
                    conn,
                }),
                CpToTun::AppRefused { reason, .. } => Some(Answer::Refused(reason)),
                _ => None,
            })
            .collect()
    }

    fn stopped_ports(&self) -> Vec<u16> {
        self.cp
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                CpToTun::AppStopped { port } => Some(port),
                _ => None,
            })
            .collect()
    }

    /// Waits for the `n`th answer and returns it.
    fn answer(&self, n: usize) -> Answer {
        wait(&format!("answer number {n} to an open"), || {
            let answers = self.answers();
            Ok(answers.get(n - 1).cloned())
        })
    }

    /// Opens, and returns the answer it got.
    fn open_and_answer(&self, conn: u64, path: &str, screen: &str) -> Answer {
        let n = self.answers().len() + 1;
        self.open(conn, path, screen);
        self.answer(n)
    }

    fn wait_stops(&self, expected: &[String]) {
        wait(&format!("the stops {expected:?}"), || {
            let stops = self.fake.stops();
            Ok((stops == expected).then_some(()))
        });
    }

    fn settle(&self) {
        assert!(
            self.cp.wait_for_inbound_workers(),
            "an open's worker was still running"
        );
    }

    /// Holds every open at its entry until the returned barrier's second
    /// half is passed. The first barrier says it has arrived.
    fn hold_opens(&self) -> (Arc<Barrier>, Arc<Barrier>) {
        let arrived = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (a, r) = (arrived.clone(), release.clone());
        before_app_open(
            &self.cp,
            Some(Arc::new(move || {
                a.wait();
                r.wait();
            })),
        );
        (arrived, release)
    }
}

fn ready(port: u16, started: bool, conn: u64) -> Answer {
    Answer::Ready {
        port,
        started,
        conn,
    }
}

// ------------------------------------------------------------------ opening

#[test]
fn opening_a_static_app_answers_ready_with_its_port() {
    let h = harness(0);
    assert_eq!(h.open_and_answer(1, "app-a", "s1"), ready(h.base, true, 1));
    let starts = h.fake.starts();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].unit, h.unit(0));
    assert_eq!(starts[0].loopback_port, loopback_port(h.base));
    assert_eq!(starts[0].app_origin, format!("https://10.7.0.1:{}", h.base));
    let ready_msg =
        h.cp.sent()
            .into_iter()
            .find_map(|m| match m {
                CpToTun::AppReady {
                    name,
                    nonce,
                    device_id,
                    model_id,
                    path,
                    ..
                } => Some((name, nonce, device_id, model_id, path)),
                _ => None,
            })
            .unwrap();
    assert_eq!(ready_msg.0, "app-a");
    assert!(ready_msg.1.is_some(), "app_ready echoed no nonce");
    assert_eq!(
        (
            ready_msg.2.as_str(),
            ready_msg.3.as_str(),
            ready_msg.4.as_str()
        ),
        (DEVICE, MODEL, "app-a")
    );
}

#[test]
fn opening_the_running_app_again_answers_started_false_without_a_restart() {
    let h = harness(1);
    assert_eq!(h.open_and_answer(1, "app-a", "s1"), ready(h.base, true, 1));
    assert_eq!(h.open_and_answer(1, "app-a", "s2"), ready(h.base, false, 1));
    assert_eq!(h.fake.starts().len(), 1);
    assert!(h.fake.stops().is_empty());
}

#[test]
fn a_reopen_from_a_new_connection_moves_the_opener() {
    let h = harness(2);
    h.open_and_answer(1, "app-a", "s1");
    assert_eq!(h.open_and_answer(2, "app-a", "s2"), ready(h.base, false, 2));
    // The first connection is no longer the opener: its going starts nothing.
    h.deliver(TunToCp::ConnectionGone { conn: 1 });
    h.clock.advance(APP_DISCONNECT_GRACE * 2);
    tick_apps(&h.cp);
    assert_eq!(
        h.open_and_answer(2, "app-a", "s3"),
        ready(h.base, false, 2),
        "the old connection's going stopped an app another connection opened"
    );
    // The new one is.
    h.deliver(TunToCp::ConnectionGone { conn: 2 });
    h.clock.advance(APP_DISCONNECT_GRACE * 2);
    tick_apps(&h.cp);
    h.wait_stops(&[h.unit(0)]);
}

#[test]
fn opening_another_app_stops_the_first() {
    let h = harness(3);
    h.open_and_answer(1, "app-a", "s1");
    assert_eq!(
        h.open_and_answer(1, "app-b", "s2"),
        ready(h.base + 1, true, 1)
    );
    assert_eq!(h.fake.stops(), vec![h.unit(0)]);
    assert_eq!(h.fake.running(), vec![h.unit(1)]);
    assert_eq!(h.stopped_ports(), vec![h.base]);
}

#[test]
fn an_app_that_never_listens_is_refused_not_ready() {
    let h = harness(4);
    h.fake.behave(Behaviour::NeverListen);
    h.open(1, "app-a", "s1");
    wait("the open to start the app", || {
        Ok((!h.fake.starts().is_empty()).then_some(()))
    });
    // Moved on each look, so the deadline passes however the open's own
    // reading of the clock interleaves with this one.
    let answer = wait("the open to give up on the app", || {
        h.clock.advance(APP_READY_DEADLINE + Duration::from_secs(1));
        Ok(h.answers().first().cloned())
    });
    assert_eq!(answer, Answer::Refused(AppRefusal::NotReady));
    h.wait_stops(&[h.unit(0)]);
}

#[test]
fn an_app_that_exits_while_starting_is_refused_exited() {
    let h = harness(5);
    h.fake.behave(Behaviour::ExitAtOnce);
    assert_eq!(
        h.open_and_answer(1, "app-a", "s1"),
        Answer::Refused(AppRefusal::Exited)
    );
}

#[test]
fn an_app_that_died_after_ready_is_started_again() {
    let h = harness(6);
    h.open_and_answer(1, "app-a", "s1");
    h.fake.kill(&h.unit(0));
    assert_eq!(h.open_and_answer(1, "app-a", "s2"), ready(h.base, true, 1));
    assert_eq!(h.fake.starts().len(), 2);
    assert_eq!(h.fake.running(), vec![h.unit(0)]);
}

#[test]
fn a_404_entry_is_refused_entry_failed() {
    let h = harness(7);
    h.fake.behave(Behaviour::Serve(answer(
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
    )));
    assert_eq!(
        h.open_and_answer(1, "app-a", "s1"),
        Answer::Refused(AppRefusal::EntryFailed)
    );
    h.wait_stops(&[h.unit(0)]);
}

#[test]
fn a_redirect_to_a_frame_refusing_page_is_refused() {
    let h = harness(8);
    h.fake.behave(Behaviour::Serve(Arc::new(|head: &str| {
        if head.starts_with("GET / ") {
            "HTTP/1.1 302 Found\r\nLocation: /app\r\nContent-Length: 0\r\n\r\n".into()
        } else {
            "HTTP/1.1 200 OK\r\nX-Frame-Options: DENY\r\nContent-Length: 0\r\n\r\n".into()
        }
    })));
    assert_eq!(
        h.open_and_answer(1, "app-a", "s1"),
        Answer::Refused(AppRefusal::RefusesFraming)
    );
    assert!(
        h.fake
            .heads()
            .iter()
            .any(|head| head.starts_with("GET /app ")),
        "the redirect was not followed: {:?}",
        h.fake.heads()
    );
}

#[test]
fn a_redirect_off_the_app_is_entry_failed() {
    let h = harness(9);
    h.fake.behave(Behaviour::Serve(answer(
        "HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/\r\nContent-Length: 0\r\n\r\n",
    )));
    assert_eq!(
        h.open_and_answer(1, "app-a", "s1"),
        Answer::Refused(AppRefusal::EntryFailed)
    );
}

#[test]
fn the_probe_sends_the_public_host() {
    let h = harness(10);
    h.open_and_answer(1, "app-a", "s1");
    let heads = h.fake.heads();
    assert_eq!(heads.len(), 1, "{heads:?}");
    let host = format!("Host: 10.7.0.1:{}\r\n", h.base);
    assert!(heads[0].contains(&host), "the probe sent {:?}", heads[0]);
    assert!(
        !heads[0].to_ascii_lowercase().contains("\r\norigin:"),
        "the probe sent an Origin: {:?}",
        heads[0]
    );
}

#[test]
fn the_entry_probe_marks_its_request() {
    let h = harness(37);
    h.open_and_answer(1, "app-a", "s1");
    let heads = h.fake.heads();
    assert!(!heads.is_empty());
    for head in &heads {
        assert!(
            head.contains("\r\nX-Tunel-Probe: 1\r\n"),
            "the probe sent {head:?}"
        );
    }
}

/// An open the server cannot start because every worker is taken is answered
/// at once, to the connection that opened it and by its nonce, with the
/// refusal an open that could not start already has. The busy open leaves
/// nothing behind that stops the same screen opening once a worker is free.
#[test]
fn an_open_with_no_worker_free_is_refused_to_its_opener_and_a_later_open_of_that_screen_succeeds() {
    let h = harness(38);
    let held = tunel_cp::testing::hold_all_worker_slots(&h.cp.cp);
    let msg = open_msg(3, "app-a", "s1");
    let TunToCp::OpenApp { frame, .. } = &msg else {
        unreachable!("open_msg builds an open")
    };
    let payload = frame.body.as_ref().unwrap()["payload"].as_str().unwrap();
    let nonce = serde_json::from_str::<serde_json::Value>(payload).unwrap()["nonce"]
        .as_str()
        .unwrap()
        .to_string();
    h.deliver(msg);

    assert_eq!(h.answer(1), Answer::Refused(AppRefusal::StartFailed));
    let refused =
        h.cp.sent()
            .into_iter()
            .find_map(|m| match m {
                CpToTun::AppRefused {
                    device_id,
                    conn,
                    nonce,
                    model_id,
                    path,
                    detail,
                    ..
                } => Some((device_id, conn, nonce, model_id, path, detail)),
                _ => None,
            })
            .unwrap();
    assert_eq!(
        refused,
        (
            DEVICE.to_string(),
            3,
            Some(nonce),
            MODEL.to_string(),
            "app-a".to_string(),
            None
        )
    );
    assert!(h.fake.starts().is_empty(), "a busy open started an app");

    drop(held);
    assert_eq!(h.open_and_answer(3, "app-a", "s1"), ready(h.base, true, 3));
}

#[test]
fn a_frame_refusing_app_is_stopped_and_refused() {
    let h = harness(11);
    h.fake.behave(Behaviour::Serve(answer(
        "HTTP/1.1 200 OK\r\nX-Frame-Options: SAMEORIGIN\r\nContent-Length: 0\r\n\r\n",
    )));
    assert_eq!(
        h.open_and_answer(1, "app-a", "s1"),
        Answer::Refused(AppRefusal::RefusesFraming)
    );
    h.wait_stops(&[h.unit(0)]);
    assert_eq!(h.stopped_ports(), vec![h.base]);
}

#[test]
fn frame_ancestors_naming_tunel_is_accepted() {
    let h = harness(12);
    h.fake.behave(Behaviour::Serve(answer(
        "HTTP/1.1 200 OK\r\nContent-Security-Policy: frame-ancestors https://10.7.0.1:8443\r\nContent-Length: 0\r\n\r\n",
    )));
    assert_eq!(h.open_and_answer(1, "app-a", "s1"), ready(h.base, true, 1));
}

#[test]
fn a_folder_without_manifest_is_refused_not_an_app() {
    let h = harness(13);
    assert_eq!(
        h.open_and_answer(1, "plain", "s1"),
        Answer::Refused(AppRefusal::NotAnApp)
    );
    assert!(h.fake.starts().is_empty());
}

/// Implicit `.html` pages, one per name, each in a folder of its own under
/// the session's working directory, or all in `pages/` when `shared`.
fn seed_pages(h: &Harness, names: &[&str], shared: bool) {
    let work = h.cp.dir.path().join("work");
    for name in names {
        let dir = if shared {
            work.join("pages")
        } else {
            work.join(name)
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.html")), "<p>hi</p>").unwrap();
    }
}

#[test]
fn tapping_another_html_in_the_same_folder_starts_its_own_server() {
    let h = harness(34);
    seed_pages(&h, &["a", "b"], true);
    assert_eq!(
        h.open_and_answer(1, "pages/a.html", "s1"),
        ready(h.base, true, 1)
    );
    assert_eq!(
        h.open_and_answer(1, "pages/b.html", "s2"),
        ready(h.base, true, 1),
        "the server for a.html was reused for b.html"
    );
    let entries: Vec<AppKind> = h.fake.starts().into_iter().map(|l| l.spec.kind).collect();
    assert_eq!(
        entries,
        vec![
            AppKind::Static {
                entry: "a.html".into()
            },
            AppKind::Static {
                entry: "b.html".into()
            },
        ]
    );
}

#[test]
fn a_successful_open_clears_the_reassigned_mark() {
    let h = harness(35);
    let names = ["p0", "p1", "p2", "p3", "p4"];
    seed_pages(&h, &names, false);
    for (i, name) in names[..4].iter().enumerate() {
        let path = format!("{name}/{name}.html");
        assert_eq!(
            h.open_and_answer(1, &path, &format!("s{i}")),
            ready(h.base + i as u16, true, 1)
        );
    }
    // The range is full: p4 takes p0's port, the least recently opened.
    assert_eq!(
        h.open_and_answer(1, "p4/p4.html", "s4"),
        ready(h.base, true, 1)
    );
    h.close("p4/p4.html", "s4");
    h.wait_stops(&[h.unit(0), h.unit(1), h.unit(2), h.unit(3), h.unit(0)]);
    assert_eq!(
        h.open_and_answer(1, "p4/p4.html", "s5"),
        ready(h.base, true, 1)
    );
    let reassigned: Vec<bool> = h.fake.starts().iter().map(|l| l.reassigned).collect();
    assert_eq!(reassigned, vec![false, false, false, false, true, false]);
}

#[test]
fn pages_filling_the_range_never_take_a_manifest_apps_port() {
    let h = harness(36);
    let names = ["p1", "p2", "p3", "p4"];
    seed_pages(&h, &names, false);
    assert_eq!(h.open_and_answer(1, "app-a", "s0"), ready(h.base, true, 1));
    for (i, name) in names[..3].iter().enumerate() {
        let path = format!("{name}/{name}.html");
        assert_eq!(
            h.open_and_answer(1, &path, &format!("s{}", i + 1)),
            ready(h.base + 1 + i as u16, true, 1)
        );
    }
    // app-a is the least recently opened, but a manifest app keeps its port.
    assert_eq!(
        h.open_and_answer(1, "p4/p4.html", "s4"),
        ready(h.base + 1, true, 1)
    );
}

// ------------------------------------------------------------------ closing

#[test]
fn close_stops_the_running_app() {
    let h = harness(14);
    h.open_and_answer(1, "app-a", "s1");
    h.close("app-a", "s1");
    h.wait_stops(&[h.unit(0)]);
    wait("tunneld to be told the port is free", || {
        Ok((h.stopped_ports() == vec![h.base]).then_some(()))
    });
}

#[test]
fn a_close_for_an_older_screen_stops_nothing() {
    let h = harness(15);
    h.open_and_answer(1, "app-a", "s1");
    h.open_and_answer(1, "app-a", "s2");
    h.close("app-a", "s1");
    // Whether a close stops is decided as it is dispatched; a reopen that
    // reuses the app shows it was not.
    assert_eq!(h.open_and_answer(1, "app-a", "s3"), ready(h.base, false, 1));
    assert!(h.fake.stops().is_empty());
}

#[test]
fn back_during_a_reopen_of_the_running_app_stops_it() {
    let h = harness(16);
    h.open_and_answer(1, "app-a", "s1");
    let (arrived, release) = h.hold_opens();
    h.open(1, "app-a", "s1");
    arrived.wait();
    before_app_open(&h.cp, None);
    h.close("app-a", "s1");
    release.wait();
    h.settle();
    h.wait_stops(&[h.unit(0)]);
    assert_eq!(h.answers().len(), 1, "the cancelled reopen was answered");
}

#[test]
fn back_while_starting_cancels_and_stops_the_unit() {
    let h = harness(17);
    h.fake.behave(Behaviour::ListenWhenReleased(ok_page()));
    h.open(1, "app-a", "s1");
    wait("the open to start the app", || {
        Ok((!h.fake.starts().is_empty()).then_some(()))
    });
    h.close("app-a", "s1");
    h.wait_stops(&[h.unit(0)]);
    h.settle();
    assert!(h.answers().is_empty(), "a cancelled open was answered");
}

#[test]
fn back_before_the_worker_runs_starts_nothing() {
    let h = harness(18);
    let (arrived, release) = h.hold_opens();
    h.open(1, "app-a", "s1");
    arrived.wait();
    before_app_open(&h.cp, None);
    h.close("app-a", "s1");
    release.wait();
    h.settle();
    assert!(h.fake.starts().is_empty());
    assert!(h.answers().is_empty());
}

#[test]
fn two_opens_in_flight_leave_only_the_second_running() {
    let h = harness(19);
    h.fake.behave(Behaviour::ListenWhenReleased(ok_page()));
    h.open(1, "app-a", "s1");
    wait("the first open to start its app", || {
        Ok((h.fake.starts().len() == 1).then_some(()))
    });
    h.open(1, "app-b", "s2");
    wait("the second open to start its app", || {
        Ok((h.fake.starts().len() == 2).then_some(()))
    });
    h.fake.release_listening();
    assert_eq!(h.answer(1), ready(h.base + 1, true, 1));
    h.settle();
    assert_eq!(h.answers().len(), 1, "the superseded open was answered");
    assert_eq!(h.fake.stops(), vec![h.unit(0)]);
    assert_eq!(h.fake.running(), vec![h.unit(1)]);
}

// ------------------------------------------------------------------ the grace

#[test]
fn connection_gone_then_reopen_within_grace_keeps_the_app() {
    let h = harness(20);
    h.open_and_answer(1, "app-a", "s1");
    h.deliver(TunToCp::ConnectionGone { conn: 1 });
    h.clock.advance(APP_DISCONNECT_GRACE / 2);
    assert_eq!(h.open_and_answer(2, "app-a", "s1"), ready(h.base, false, 2));
    h.clock.advance(APP_DISCONNECT_GRACE);
    tick_apps(&h.cp);
    assert_eq!(
        h.open_and_answer(2, "app-a", "s1"),
        ready(h.base, false, 2),
        "the grace a reopen cleared still stopped the app"
    );
    assert!(h.fake.stops().is_empty());
}

#[test]
fn connection_gone_past_grace_stops_the_app() {
    let h = harness(21);
    h.open_and_answer(1, "app-a", "s1");
    h.deliver(TunToCp::ConnectionGone { conn: 1 });
    h.clock
        .advance(APP_DISCONNECT_GRACE - Duration::from_secs(1));
    tick_apps(&h.cp);
    h.clock.advance(Duration::from_secs(2));
    tick_apps(&h.cp);
    h.wait_stops(&[h.unit(0)]);
}

#[test]
fn connection_gone_inside_the_grace_stops_nothing_yet() {
    let h = harness(22);
    h.open_and_answer(1, "app-a", "s1");
    h.deliver(TunToCp::ConnectionGone { conn: 1 });
    h.clock
        .advance(APP_DISCONNECT_GRACE - Duration::from_secs(1));
    tick_apps(&h.cp);
    // A stop decided by that tick would leave nothing to reuse.
    assert_eq!(h.open_and_answer(1, "app-a", "s1"), ready(h.base, false, 1));
}

#[test]
fn another_connection_closing_does_not_start_the_grace() {
    let h = harness(23);
    h.open_and_answer(1, "app-a", "s1");
    h.deliver(TunToCp::ConnectionGone { conn: 2 });
    h.clock.advance(APP_DISCONNECT_GRACE * 2);
    tick_apps(&h.cp);
    assert_eq!(h.open_and_answer(1, "app-a", "s1"), ready(h.base, false, 1));
    assert!(h.fake.stops().is_empty());
}

#[test]
fn a_lost_link_starts_the_grace() {
    let h = harness(24);
    h.open_and_answer(1, "app-a", "s1");
    h.cp.collect_link().close();
    wait(
        "the app to stop once the link is gone past the grace",
        || {
            h.clock
                .advance(APP_DISCONNECT_GRACE + Duration::from_secs(1));
            tick_apps(&h.cp);
            Ok((h.fake.stops() == vec![h.unit(0)]).then_some(()))
        },
    );
}

#[test]
fn connection_gone_during_a_reuse_arms_the_grace_for_the_new_opener() {
    let h = harness(33);
    h.open_and_answer(1, "app-a", "s1");
    h.settle();
    // The reuse asks whether the app still runs; the new opener's connection
    // closes while it asks.
    let (arrived, release) = h.fake.hold_next_is_running();
    h.open(2, "app-a", "s1");
    arrived.wait();
    h.deliver(TunToCp::ConnectionGone { conn: 2 });
    release.wait();
    assert_eq!(h.answer(2), ready(h.base, false, 2));
    h.settle();
    h.clock
        .advance(APP_DISCONNECT_GRACE - Duration::from_secs(1));
    tick_apps(&h.cp);
    h.clock.advance(Duration::from_secs(2));
    tick_apps(&h.cp);
    h.wait_stops(&[h.unit(0)]);
}

#[test]
fn relay_failure_stops_the_app() {
    let h = harness(25);
    h.open_and_answer(1, "app-a", "s1");
    h.deliver(TunToCp::AppRelayFailed {
        port: h.base + 2,
        reason: AppRefusal::PortUnavailable,
    });
    h.deliver(TunToCp::AppRelayFailed {
        port: h.base,
        reason: AppRefusal::PortUnavailable,
    });
    h.wait_stops(&[h.unit(0)]);
}

// ------------------------------------------------------------------ leftovers

#[test]
fn a_unit_left_by_a_previous_cp_is_stopped_at_start_and_before_open() {
    // At start: the daemon's own construction stops it.
    let fake = Fake::new();
    let base = ports_for(26);
    let leftover = unit_for_port(base + 3);
    fake.plant(&leftover);
    let dir = tempfile::tempdir().unwrap();
    let _cp = CpBuilder::new(dir.path())
        .app_launcher(fake.clone())
        .app_ports(base..=base + 3)
        .bind();
    wait("the left unit to be stopped at start", || {
        Ok((fake.stops() == vec![leftover.clone()]).then_some(()))
    });

    // Before an open: a one-shot handle never sweeps, and the open stops the
    // unit holding its port before starting its own.
    let h = harness(27);
    h.fake.plant(&h.unit(0));
    h.open_and_answer(1, "app-a", "s1");
    assert_eq!(
        h.fake.events(),
        vec![
            format!("stop:{}", h.unit(0)),
            format!("start:{}", h.unit(0))
        ]
    );
}

#[test]
fn stop_all_on_start_does_not_block_construction() {
    let fake = Fake::new();
    let base = ports_for(28);
    fake.plant(&unit_for_port(base));
    let release = fake.hold_next_stop();
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path())
        .app_launcher(fake.clone())
        .app_ports(base..=base + 3);
    let constructing = std::thread::spawn(move || builder.try_bind().map(|_| ()));
    wait("construction to finish while the stop is held", || {
        Ok(constructing.is_finished().then_some(()))
    });
    constructing.join().unwrap().unwrap();
    release.send(()).unwrap();
    wait("the held stop to finish", || {
        Ok((fake.stops().len() == 1).then_some(()))
    });
}

#[test]
fn a_sweep_whose_stop_panics_still_lets_a_later_open_proceed() {
    let fake = Fake::new();
    let base = ports_for(34);
    fake.plant(&unit_for_port(base + 3));
    fake.panic_next_stop();
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path())
        .app_launcher(fake.clone())
        .app_ports(base..=base + 3);
    seed_work(&builder.config().registry_path, &dir.path().join("work"));
    let cp = builder.bind();
    tunel_cp::testing::deliver(&cp, open_msg(1, "app-a", "s1")).unwrap();
    wait("the open after a panicked sweep to start its app", || {
        Ok((!fake.starts().is_empty()).then_some(()))
    });
}

#[test]
fn every_stop_tells_tunneld_the_port_is_free() {
    let h = harness(29);
    h.open_and_answer(1, "app-a", "s1");
    h.open_and_answer(1, "app-b", "s2");
    h.close("app-b", "s2");
    h.wait_stops(&[h.unit(0), h.unit(1)]);
    wait("an app_stopped for every stop", || {
        Ok((h.stopped_ports() == vec![h.base, h.base + 1]).then_some(()))
    });
}

#[test]
fn close_runs_off_the_link_reader() {
    let h = harness(30);
    h.open_and_answer(1, "app-a", "s1");
    let release = h.fake.hold_next_stop();
    let cp = h.cp.cp.clone();
    let msg = close_msg(1, "app-a", "s1");
    // The link reader is what calls dispatch; it must come back while the
    // stop it caused is still blocked, or the `stop_ack` behind it waits.
    let dispatching = std::thread::spawn(move || tunel_cp::testing::deliver(&cp, msg));
    wait("the close to return while its stop is held", || {
        Ok(dispatching.is_finished().then_some(()))
    });
    dispatching.join().unwrap().unwrap();
    assert!(h.fake.stops().is_empty(), "the stop was not held");
    release.send(()).unwrap();
    h.wait_stops(&[h.unit(0)]);
}

#[test]
fn an_unsigned_open_app_is_refused_open_app() {
    // The daemon's own construction: only the daemon writes a refusal into a
    // session's trace.
    let fake = Fake::new();
    let base = ports_for(31);
    let dir = tempfile::tempdir().unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.path().join("cp.sock")).unwrap();
    let builder = CpBuilder::new(dir.path())
        .app_launcher(fake.clone())
        .app_ports(base..=base + 3);
    let registry = builder.config().registry_path;
    let cp = builder.bind();
    let link = tunel_cp::testing::collect(cp.clone(), listener);
    seed_work(&registry, &dir.path().join("work"));
    let body = serde_json::json!({
        "action": "open_app",
        "model_id": MODEL,
        "path": "app-a",
        "screen": "s1",
        "nonce": fresh_nonce(),
        "issued_at": proto::frame::now_ms(),
    });
    tunel_cp::testing::deliver(
        &cp,
        TunToCp::OpenApp {
            device_id: DEVICE.into(),
            conn: 1,
            frame: control_frame("open_app", body),
            tunel_origin: TUNEL_ORIGIN.into(),
        },
    )
    .unwrap();
    assert!(tunel_cp::testing::wait_for_inbound_workers(&cp));
    let refused = link.records("refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["command"].as_str(), Some("open_app"));
    assert!(fake.starts().is_empty());
    assert!(!link
        .sent()
        .iter()
        .any(|m| matches!(m, CpToTun::AppReady { .. } | CpToTun::AppRefused { .. })));
}

// ------------------------------------------------------------------ the unit

#[test]
fn an_app_unit_cannot_reach_the_adapter_or_the_staging_socket() {
    let paths = app_control_paths(
        Path::new("/s/cp.sock"),
        Path::new("/s/registry.json"),
        Path::new("/s/store"),
        Path::new("/s/adapter.sock"),
    );
    assert!(paths.contains(&PathBuf::from("/s/adapter.sock")));
    assert!(paths.contains(&PathBuf::from(UPDATER_STAGE_SOCKET)));
    assert_eq!(UPDATER_STAGE_SOCKET, "/run/tunel-updated/stage.sock");
    // Everything a resident's unit hides, too.
    for p in tunel_cp::launcher::control_paths(
        Path::new("/s/cp.sock"),
        Path::new("/s/registry.json"),
        Path::new("/s/store"),
        Path::new("/s/adapter.sock"),
    ) {
        assert!(
            paths.contains(&p),
            "{} is reachable from an app",
            p.display()
        );
    }
}

#[test]
fn the_units_an_open_starts_hide_the_control_paths() {
    let h = harness(32);
    h.open_and_answer(1, "app-a", "s1");
    let starts = h.fake.starts();
    let paths = &starts[0].control_paths;
    assert!(paths.contains(&h.cp.cfg.adapter_socket));
    assert!(paths.contains(&PathBuf::from(UPDATER_STAGE_SOCKET)));
}

#[test]
fn a_namespace_failure_is_named_in_the_start_error() {
    let launcher = SystemdAppLauncher::with_runner(|argv, _| {
        Ok(if argv[0] == "journalctl" {
            tunel_cp::launcher::Ran::exited(
                0,
                "tunel-app-8600.service: Failed to set up mount namespacing: Permission denied\n\
                 tunel-app-8600.service: Main process exited, code=exited, status=226/NAMESPACE\n",
            )
        } else {
            tunel_cp::launcher::Ran::exited(1, "")
        })
    });
    let dir = tempfile::tempdir().unwrap();
    let launch = AppLaunch {
        unit: unit_for_port(8600),
        spec: tunel_cp::app::manifest::AppSpec {
            name: "a".into(),
            folder: dir.path().to_path_buf(),
            kind: tunel_cp::app::manifest::AppKind::Static {
                entry: "index.html".into(),
            },
            from_manifest: true,
        },
        loopback_port: 18600,
        app_origin: "https://10.7.0.1:8600".into(),
        tunel_cp_bin: "/usr/local/bin/tunel-cp".into(),
        control_paths: Vec::new(),
        limits: Default::default(),
        home: dir.path().to_path_buf(),
        reassigned: false,
    };
    let err = launcher.start(&launch).unwrap_err().to_string();
    assert!(
        err.contains("cannot build a mount namespace"),
        "the start error did not name the namespace failure: {err}"
    );
}

use proto::testing::WAIT;
use proto::update::TunToUpdater;
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tunneld::deploy_decline::{DeployDecisions, DECLINE_TIMEOUT};

fn fixture() -> (tempfile::TempDir, UnixListener, Arc<DeployDecisions>) {
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("stage.sock")).unwrap();
    let decisions = Arc::new(DeployDecisions::new(Some(&dir.path().join("card.sock"))));
    decisions.note_card("req-1");
    (dir, listener, decisions)
}

fn approval() -> TunToUpdater {
    TunToUpdater::Response {
        device_id: "other-device".into(),
        payload: json!({ "request_id": "req-1" }),
    }
}

#[tokio::test(start_paused = true)]
async fn decline_deadline_includes_waiting_for_an_approval_in_a_full_updater_queue() {
    let (_dir, _listener, decisions) = fixture();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    tx.send(approval()).await.unwrap();
    let forward = decisions.forward(&tx, approval());
    tokio::pin!(forward);
    assert!(matches!(
        futures_util::poll!(forward.as_mut()),
        std::task::Poll::Pending
    ));
    let decline = decisions.decline("req-1");
    tokio::pin!(decline);
    assert!(matches!(
        futures_util::poll!(decline.as_mut()),
        std::task::Poll::Pending
    ));
    tokio::time::advance(DECLINE_TIMEOUT).await;
    assert!(matches!(
        futures_util::poll!(decline.as_mut()),
        std::task::Poll::Ready(false)
    ));
}

#[tokio::test]
async fn only_a_cleared_stage_counts_as_a_decline() {
    let (_dir, listener, decisions) = fixture();
    for answer in [
        json!({ "ok": true, "cleared": true }),
        json!({ "ok": true, "cleared": false }),
        json!({ "ok": false, "error": "different-stage" }),
        json!({ "ok": false, "cleared": true }),
        json!({ "cleared": true }),
    ] {
        let expected = answer["ok"] == true && answer["cleared"] == true;
        let task = tokio::spawn({
            let decisions = decisions.clone();
            async move { decisions.decline("req-1").await }
        });
        let (socket, _) = tokio::time::timeout(WAIT, listener.accept())
            .await
            .unwrap()
            .unwrap();
        let (read, mut write) = socket.into_split();
        let mut request = String::new();
        BufReader::new(read).read_line(&mut request).await.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&request).unwrap(),
            json!({ "verb": "cancel", "request_id": "req-1" })
        );
        let mut bytes = serde_json::to_vec(&answer).unwrap();
        bytes.push(b'\n');
        write.write_all(&bytes).await.unwrap();
        assert_eq!(task.await.unwrap(), expected);
    }
    assert!(!decisions.decline("not-current").await);
    assert!(!DeployDecisions::default().decline("req-1").await);
}

#[tokio::test]
async fn approval_forwarded_first_refuses_decline_even_after_card_replay() {
    let (_dir, listener, decisions) = fixture();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    decisions.forward(&tx, approval()).await.unwrap();
    assert!(matches!(
        rx.recv().await,
        Some(TunToUpdater::Response { .. })
    ));
    decisions.note_card("req-1");
    let decline = decisions.decline("req-1");
    tokio::pin!(decline);
    assert!(matches!(
        futures_util::poll!(decline.as_mut()),
        std::task::Poll::Ready(false)
    ));
    decisions.note_card("req-2");
    assert!(!decisions.decline("req-1").await);
    let cancel = decisions.decline("req-2");
    tokio::pin!(cancel);
    assert!(matches!(
        futures_util::poll!(cancel.as_mut()),
        std::task::Poll::Pending
    ));
    let answer = async {
        let (mut socket, _) = tokio::time::timeout(WAIT, listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = String::new();
        BufReader::new(&mut socket)
            .read_line(&mut request)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&request).unwrap(),
            json!({ "verb": "cancel", "request_id": "req-2" })
        );
        socket
            .write_all(b"{\"ok\":true,\"cleared\":true}\n")
            .await
            .unwrap();
    };
    let (cancelled, ()) = tokio::join!(cancel, answer);
    assert!(cancelled);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    decisions
        .forward(
            &tx,
            TunToUpdater::Response {
                device_id: "next-device".into(),
                payload: json!({ "request_id": "req-2" }),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        rx.recv().await,
        Some(TunToUpdater::Response { .. })
    ));
    let decline = decisions.decline("req-2");
    tokio::pin!(decline);
    assert!(matches!(
        futures_util::poll!(decline.as_mut()),
        std::task::Poll::Ready(false)
    ));
}

#[tokio::test]
async fn cancel_holds_the_request_gate_until_the_stage_answers() {
    let (_dir, listener, decisions) = fixture();
    let cancel = tokio::spawn({
        let decisions = decisions.clone();
        async move { decisions.decline("req-1").await }
    });
    let (socket, _) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let (read, mut write) = socket.into_split();
    let mut request = String::new();
    BufReader::new(read).read_line(&mut request).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let forward = decisions.forward(&tx, approval());
    tokio::pin!(forward);
    assert!(matches!(
        futures_util::poll!(forward.as_mut()),
        std::task::Poll::Pending
    ));
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    write
        .write_all(b"{\"ok\":true,\"cleared\":true}\n")
        .await
        .unwrap();
    assert!(cancel.await.unwrap());
    forward.await.unwrap();
    assert!(matches!(
        rx.recv().await,
        Some(TunToUpdater::Response { .. })
    ));
}

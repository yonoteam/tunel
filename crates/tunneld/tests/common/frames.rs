//! Each integration target declares only the shared helpers it uses.

use proto::testing::WAIT;
use proto::wire::ServerMsg;

pub(crate) async fn recv_frame(client: &mut client_core::Client) -> ServerMsg {
    tokio::time::timeout(WAIT, client.recv())
        .await
        .expect("timed out")
        .unwrap()
        .expect("closed")
}

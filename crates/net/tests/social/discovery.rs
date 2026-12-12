use crate::common::{N, make_friends};
use lumora_proto::NetEvent;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// Needs internet: friends are found purely through iroh's n0 discovery (no address registry).
/// Run with `cargo test -p lumora-net --test social -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn real_discovery_friend_request() {
    async fn boot_ephemeral() -> N {
        let mut h = lumora_net::start_ephemeral();
        let id = loop {
            if let NetEvent::Ready { me } = h.events.recv().await.unwrap() {
                break me.id;
            }
        };
        N { h, id, secret: [0; 32], dir: PathBuf::new() }
    }
    let mut a = boot_ephemeral().await;
    let mut b = boot_ephemeral().await;
    // Give both endpoints time to publish their address to the discovery service.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let t = Instant::now();
    make_friends(&mut a, &mut b).await;
    eprintln!("real discovery: request -> both online in {:?}", t.elapsed());
}

//! The bound on a listener's graceful shutdown (#13508), on real sockets.
//!
//! The stalled peer asks for a body with no end and reads only its first
//! bytes, so the server's response stays open while the peer lives, whatever
//! the host's socket buffers hold.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use futures_util::future::BoxFuture;
use futures_util::stream;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};

use super::*;

/// One frame of the `/endless` body; every frame borrows these bytes.
static CHUNK: [u8; 16 << 10] = [b'x'; 16 << 10];
/// The 5 s the console states, and room for a slow host.
const LIMIT: Duration = Duration::from_secs(15);

/// Every peer is the host's own login.
struct Owner;

impl PeerResolver for Owner {
    fn whois(&self, _ip: IpAddr) -> BoxFuture<'_, Result<PeerIdentity, WhoisError>> {
        Box::pin(async {
            Ok(PeerIdentity {
                login: "owner@example.com".to_owned(),
                tagged: false,
                node_name: None,
            })
        })
    }
}

/// `/endless`, and `/slow`, which says when it runs and answers when released.
struct Routes {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    router: Router,
}

/// A body that never ends; the server holds only the frames not yet sent.
///
/// #13508: a finite body proves nothing. hyper counts its last frame as written
/// once queued, and a graceful shutdown then closes the connection at once.
fn endless() -> Body {
    Body::from_stream(stream::repeat(Ok::<&'static [u8], Infallible>(&CHUNK)))
}

fn routes() -> Routes {
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (inside, go) = (Arc::clone(&entered), Arc::clone(&release));
    let slow = move || {
        let (inside, go) = (Arc::clone(&inside), Arc::clone(&go));
        async move {
            inside.notify_one();
            go.notified().await;
            "finished"
        }
    };
    let router = Router::new()
        .route("/endless", get(|| async { endless() }))
        .route("/slow", get(slow));
    Routes {
        entered,
        release,
        router,
    }
}

async fn request(addr: SocketAddr, path: &str) -> TcpStream {
    let mut conn = TcpStream::connect(addr).await.expect("connect");
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    conn.write_all(req.as_bytes()).await.expect("send");
    conn
}

async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Stops the server at `addr` while one peer is stalled and one response is
/// in progress: the response finishes and `served` ends within [`LIMIT`], but
/// not before the drain bound, which would mean that no peer was stalled.
async fn stalled_shutdown(
    addr: SocketAddr,
    routes: &Routes,
    stop: &watch::Sender<bool>,
    served: impl Future<Output = anyhow::Result<()>>,
) {
    let mut stalled = request(addr, "/endless").await;
    let mut head = [0_u8; 12];
    stalled.read_exact(&mut head).await.expect("a response");
    assert_eq!(&head, b"HTTP/1.1 200");
    let mut slow = request(addr, "/slow").await;
    routes.entered.notified().await;

    // Read before the signal, so a slow host can only add to the elapsed time.
    let signalled = tokio::time::Instant::now();
    stop.send(true).expect("the server runs");
    let refused = async { while TcpStream::connect(addr).await.is_ok() {} };
    tokio::time::timeout(LIMIT, refused)
        .await
        .expect("the listener closes at once");
    routes.release.notify_one();
    let mut answer = String::new();
    slow.read_to_string(&mut answer).await.expect("the answer");
    assert!(answer.ends_with("finished"), "cut short: {answer}");

    tokio::time::timeout(LIMIT, served)
        .await
        .expect("a stalled peer held the shutdown")
        .expect("the bound is no server error");
    let elapsed = signalled.elapsed();
    assert!(
        elapsed >= drain::SHUTDOWN_DRAIN,
        "the peer was not stalled: the server drained in {elapsed:?}"
    );
    // Until here the peer was connected and had read nothing more.
    drop(stalled);
}

/// Fails without the bound: `wait_primary` then waits for the stalled peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_peer_cannot_hold_the_loopback_shutdown() {
    let routes = routes();
    let (stop, rx) = watch::channel(false);
    let listeners = serve_listeners(
        &["127.0.0.1:0".parse().expect("addr")],
        &routes.router,
        Arc::new(Owner),
        &OwnMagicDns::default(),
        move || stopped(rx.clone()),
    )
    .await
    .expect("serve listeners");
    let addr = listeners.bound[0];
    stalled_shutdown(addr, &routes, &stop, listeners.wait_primary()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_peer_cannot_hold_the_tailnet_shutdown() {
    let routes = routes();
    let (stop, rx) = watch::channel(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let gate = Arc::new(TailnetPeerGate::new(Arc::new(Owner), addr.ip()));
    let task = tokio::spawn(serve_tailnet(
        listener,
        routes.router.clone(),
        gate,
        stopped(rx),
    ));
    let served = async { Ok::<_, anyhow::Error>(task.await??) };
    stalled_shutdown(addr, &routes, &stop, served).await;
}

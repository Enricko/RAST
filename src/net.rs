//! Connections that end.
//!
//! A browser that goes away usually says so. A laptop that is closed, a phone
//! that leaves the Wi-Fi and a router that restarts say nothing: RAST would
//! keep such a connection, and what serves it, until its own next write
//! fails, which for a quiet WebSocket is never.

use std::time::Duration;

use axum::serve::{ListenerExt, TapIo};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// A quiet connection is asked for a sign of life after this long, …
const QUIET: Duration = Duration::from_secs(60);
/// … again after this long without one, …
const AGAIN: Duration = Duration::from_secs(20);
/// … this many times.
const ASKED: u32 = 4;
/// How long the other side of a tunnel gets once one side has closed.
const LAST_WORDS: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 10_000 });

/// `listener`, whose connections end when the other end is gone: within
/// about two and a half minutes. The operating system asks for the sign of
/// life and the other end's answers it: a sleeping browser tab or a paused
/// download keeps its connection.
pub fn watched(listener: TcpListener) -> TapIo<TcpListener, fn(&mut TcpStream)> {
    listener.tap_io(|stream| ask_for_life(stream))
}

fn ask_for_life(stream: &TcpStream) {
    let asked = socket2::TcpKeepalive::new()
        .with_time(QUIET)
        .with_interval(AGAIN)
        .with_retries(ASKED);
    if let Err(error) = socket2::SockRef::from(stream).set_tcp_keepalive(&asked) {
        tracing::debug!(%error, "a connection without signs of life");
    }
}

/// Carry an upgraded connection (a WebSocket) both ways until it ends. Once
/// one side has closed, the other gets [`LAST_WORDS`]: a program that never
/// closes its own side would keep both connections open for good.
pub async fn tunnel<A, B>(a: A, b: B)
where
    A: AsyncRead + AsyncWrite,
    B: AsyncRead + AsyncWrite,
{
    let (mut from_a, mut to_a) = tokio::io::split(a);
    let (mut from_b, mut to_b) = tokio::io::split(b);
    let there = async {
        let _ = tokio::io::copy(&mut from_a, &mut to_b).await;
        let _ = to_b.shutdown().await;
    };
    let back = async {
        let _ = tokio::io::copy(&mut from_b, &mut to_a).await;
        let _ = to_a.shutdown().await;
    };
    tokio::pin!(there, back);
    tokio::select! {
        () = &mut there => { let _ = tokio::time::timeout(LAST_WORDS, back).await; }
        () = &mut back => { let _ = tokio::time::timeout(LAST_WORDS, there).await; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn an_accepted_connection_is_asked_for_signs_of_life() {
        use axum::serve::Listener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let mut listener = watched(listener);
        let _browser = TcpStream::connect(at).await.unwrap();
        let (stream, _) = listener.accept().await;
        let socket = socket2::SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        #[cfg(target_os = "linux")]
        {
            assert_eq!(socket.tcp_keepalive_time().unwrap(), QUIET);
            assert_eq!(socket.tcp_keepalive_interval().unwrap(), AGAIN);
            assert_eq!(socket.tcp_keepalive_retries().unwrap(), ASKED);
        }
    }

    #[tokio::test]
    async fn a_tunnel_carries_both_ways_and_what_was_said_last() {
        let (mut browser, a) = tokio::io::duplex(64);
        let (mut app, b) = tokio::io::duplex(64);
        let tunnel = tokio::spawn(tunnel(a, b));
        browser.write_all(b"hello").await.unwrap();
        let mut heard = [0; 5];
        app.read_exact(&mut heard).await.unwrap();
        assert_eq!(&heard, b"hello");
        // The browser closes; the app's answer to that still arrives.
        browser.shutdown().await.unwrap();
        assert_eq!(app.read(&mut heard).await.unwrap(), 0);
        app.write_all(b"bye").await.unwrap();
        drop(app);
        let mut last = Vec::new();
        browser.read_to_end(&mut last).await.unwrap();
        assert_eq!(last, b"bye");
        tunnel.await.unwrap();
    }

    #[tokio::test]
    async fn a_side_that_never_closes_does_not_keep_the_tunnel() {
        for browser_closes in [true, false] {
            let (browser, a) = tokio::io::duplex(64);
            let (app, b) = tokio::io::duplex(64);
            let tunnel = tokio::spawn(tunnel(a, b));
            let (closes, mut stays) = if browser_closes {
                (browser, app)
            } else {
                (app, browser)
            };
            drop(closes);
            // It ends although this side is still open.
            tokio::time::timeout(LAST_WORDS * 20, tunnel)
                .await
                .expect("the tunnel ended")
                .unwrap();
            assert_eq!(stays.read(&mut [0; 4]).await.unwrap(), 0);
        }
    }
}

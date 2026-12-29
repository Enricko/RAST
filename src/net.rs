//! Connections that end.
//!
//! A browser that goes away usually says so. A laptop that is closed, a phone
//! that leaves the Wi-Fi and a router that restarts say nothing: RAST would
//! keep such a connection, and what serves it, until its own next write
//! fails, which for a quiet WebSocket is never.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use axum::serve::{ListenerExt, TapIo};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// A quiet connection is asked for a sign of life after this long, …
const QUIET: Duration = Duration::from_secs(60);
/// … again after this long without one, …
const AGAIN: Duration = Duration::from_secs(20);
/// … this many times.
const ASKED: u32 = 4;
/// Once one side of a tunnel has closed, the other may go on for as long as
/// it says something within this time.
const LAST_WORDS: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 60_000 });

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
/// one side has closed, the other finishes what it still sends; one that
/// only stays open ends after [`LAST_WORDS`], where a program that never
/// closes its own side would keep both connections for good.
pub async fn tunnel<A, B>(a: A, b: B)
where
    A: AsyncRead + AsyncWrite,
    B: AsyncRead + AsyncWrite,
{
    let (from_a, to_a) = tokio::io::split(a);
    let (from_b, to_b) = tokio::io::split(b);
    let carried = AtomicU64::new(0);
    let there = carry(from_a, to_b, &carried);
    let back = carry(from_b, to_a, &carried);
    tokio::pin!(there, back);
    tokio::select! {
        () = &mut there => finish(back, &carried).await,
        () = &mut back => finish(there, &carried).await,
    }
}

/// Everything from one side to the other, whose end it then passes on.
async fn carry(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    carried: &AtomicU64,
) {
    let mut buffer = vec![0; 8 * 1024];
    while let Ok(read @ 1..) = from.read(&mut buffer).await {
        if to.write_all(&buffer[..read]).await.is_err() || to.flush().await.is_err() {
            break;
        }
        carried.fetch_add(read as u64, Ordering::Relaxed);
    }
    let _ = to.shutdown().await;
}

async fn finish(rest: impl std::future::Future<Output = ()>, carried: &AtomicU64) {
    tokio::pin!(rest);
    loop {
        let before = carried.load(Ordering::Relaxed);
        if tokio::time::timeout(LAST_WORDS, &mut rest).await.is_ok()
            || carried.load(Ordering::Relaxed) == before
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn an_answer_that_takes_long_arrives_whole() {
        let (mut client, a) = tokio::io::duplex(64);
        let (mut app, b) = tokio::io::duplex(64);
        let tunnel = tokio::spawn(tunnel(a, b));
        client.write_all(b"all of it, please").await.unwrap();
        client.shutdown().await.unwrap();
        let answer = tokio::spawn(async move {
            let mut asked = Vec::new();
            app.read_to_end(&mut asked).await.unwrap();
            // Three times as long as a silence may be.
            for _ in 0..12 {
                tokio::time::sleep(LAST_WORDS / 4).await;
                app.write_all(b"some more ").await.unwrap();
            }
        });
        let mut heard = Vec::new();
        client.read_to_end(&mut heard).await.unwrap();
        assert_eq!(heard.len(), 12 * 10);
        answer.await.unwrap();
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

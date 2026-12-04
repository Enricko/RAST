//! The Browser's only way out: an HTTP proxy on `127.0.0.1` that connects to
//! public internet addresses only (from RAST AI's browser). Chrome's unit
//! may reach nothing but `127.0.0.1`, so this server, its private networks
//! and other local services stay out of reach of every page.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{OnceCell, Semaphore},
};

static PROXY: OnceCell<u16> = OnceCell::const_new();

/// The proxy's port on 127.0.0.1 (started on first use).
pub async fn port() -> Result<u16, String> {
    PROXY
        .get_or_try_init(|| async {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .map_err(|e| format!("the browser's proxy did not start: {e}"))?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            tokio::spawn(serve(listener));
            Ok(port)
        })
        .await
        .copied()
}

async fn serve(listener: TcpListener) {
    let room = Arc::new(Semaphore::new(1024));
    loop {
        let Ok((client, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(permit) = room.clone().try_acquire_owned() else {
            continue;
        };
        tokio::spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(Duration::from_secs(4 * 3600), proxy_one(client)).await;
        });
    }
}

const PRIVATE: &str =
    "RAST's Browser opens public web addresses; this one is on this server or a private network.";
const NOT_FOUND: &str = "This address could not be found.";
const UNREACHABLE: &str = "This address did not answer.";
const BAD_PORT: &str = "RAST's Browser connects to ports 80, 443 and 1024 and up.";

/// Addresses on the public internet (not this server, private networks,
/// link-local, carrier-grade NAT, documentation or reserved ranges).
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (b == 18 || b == 19))
                || (a == 192 && b == 0 && c == 0))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first == 0x2001 && v6.segments()[1] == 0x0db8)
                || first == 0x0064)
        }
    }
}

/// Where a request goes: `host:port` (`[v6]:port`), checked.
fn split_target(target: &str, default_port: u16) -> Option<(String, u16)> {
    let (host, port) = if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        (host, port)
    } else {
        match target.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (target, default_port),
        }
    };
    let fine = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'));
    fine.then(|| (host.to_ascii_lowercase(), port))
}

/// Ports a page may reach: the web's, and none of the low service ports
/// (mail, SSH and the like).
fn port_allowed(port: u16) -> bool {
    port == 80 || port == 443 || port >= 1024
}

/// Connect to `host:port` when every address it has is public.
async fn open_public(host: &str, port: u16) -> Result<TcpStream, &'static str> {
    if !port_allowed(port) {
        return Err(BAD_PORT);
    }
    let found = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| NOT_FOUND)?
    .map_err(|_| NOT_FOUND)?;
    let addresses: Vec<SocketAddr> = found.collect();
    if addresses.is_empty() {
        return Err(NOT_FOUND);
    }
    if addresses.iter().any(|a| !is_public(a.ip())) {
        return Err(PRIVATE);
    }
    for address in addresses {
        if let Ok(Ok(stream)) =
            tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(address)).await
        {
            let _ = stream.set_nodelay(true);
            return Ok(stream);
        }
    }
    Err(UNREACHABLE)
}

async fn refuse(client: &mut TcpStream, status: &str, message: &str) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>{status}</title><p style=\"font:16px system-ui,sans-serif;margin:2em\">{message}</p>"
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(head.as_bytes()).await?;
    client.write_all(body.as_bytes()).await?;
    client.shutdown().await
}

fn status_for(message: &str) -> &'static str {
    if message == NOT_FOUND || message == UNREACHABLE {
        "502 Bad Gateway"
    } else {
        "403 Forbidden"
    }
}

/// One proxy connection: `CONNECT host:port` (HTTPS, WebSockets) or one
/// plain `http://` request (sent on with `Connection: close`).
async fn proxy_one(mut client: TcpStream) -> std::io::Result<()> {
    let _ = client.set_nodelay(true);
    let mut head = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let end = loop {
        let n = tokio::time::timeout(Duration::from_secs(15), client.read(&mut chunk))
            .await
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&chunk[..n]);
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if head.len() > 64 * 1024 {
            return refuse(
                &mut client,
                "431 Request Header Fields Too Large",
                "Too large.",
            )
            .await;
        }
    };
    let rest = head.split_off(end);
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(target), Some(version)) = (first.next(), first.next(), first.next())
    else {
        return refuse(&mut client, "400 Bad Request", "Not a request.").await;
    };
    let connect = method.eq_ignore_ascii_case("CONNECT");
    let (host, port, path) = if connect {
        match split_target(target, 443) {
            Some((host, port)) => (host, port, String::new()),
            None => return refuse(&mut client, "400 Bad Request", "Not an address.").await,
        }
    } else {
        let Some(after) = target
            .get(..7)
            .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
            .map(|_| &target[7..])
        else {
            return refuse(&mut client, "400 Bad Request", "Not an http address.").await;
        };
        let (authority, path) = match after.find(['/', '?']) {
            Some(at) => (&after[..at], &after[at..]),
            None => (after, "/"),
        };
        let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
        match split_target(authority, 80) {
            Some((host, port)) => {
                let path = if path.starts_with('?') {
                    format!("/{path}")
                } else {
                    path.to_string()
                };
                (host, port, path)
            }
            None => return refuse(&mut client, "400 Bad Request", "Not an address.").await,
        }
    };
    let mut upstream = match open_public(&host, port).await {
        Ok(stream) => stream,
        Err(message) => return refuse(&mut client, status_for(message), message).await,
    };
    if connect {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;
    } else {
        let mut request = format!("{method} {path} {version}\r\n");
        for line in lines.filter(|l| !l.is_empty()) {
            let name = line
                .split(':')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "proxy-connection" | "proxy-authorization" | "connection" | "keep-alive"
            ) {
                continue;
            }
            request.push_str(line);
            request.push_str("\r\n");
        }
        request.push_str("Connection: close\r\n\r\n");
        upstream.write_all(request.as_bytes()).await?;
    }
    upstream.write_all(&rest).await?;
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_reached() {
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.100",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
        for public in ["1.1.1.1", "142.250.72.14", "2606:4700:4700::1111"] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn targets_and_ports_are_checked() {
        assert_eq!(
            split_target("example.com:443", 443),
            Some(("example.com".into(), 443))
        );
        assert_eq!(
            split_target("[2606:4700::1]:8443", 443),
            Some(("2606:4700::1".into(), 8443))
        );
        assert_eq!(
            split_target("Example.COM", 80),
            Some(("example.com".into(), 80))
        );
        assert_eq!(split_target("bad host:80", 80), None);
        assert!(port_allowed(443) && port_allowed(80) && port_allowed(8080));
        assert!(!port_allowed(22) && !port_allowed(25));
    }

    #[tokio::test]
    async fn a_page_reaching_this_server_is_turned_away() {
        let port = port().await.expect("proxy");
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        stream
            .write_all(b"CONNECT 127.0.0.1:8720 HTTP/1.1\r\nHost: 127.0.0.1:8720\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        assert!(answer.contains("public web addresses"));
    }
}

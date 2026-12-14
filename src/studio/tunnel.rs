//! The Cloudflare Tunnel that runs on this server. Its client, `cloudflared`,
//! has a status page on loopback that says which tunnel it is, whether it is
//! connected, and which names it hands to whom. RAST reads that page, so
//! nobody has to look up the tunnel's ID; it never reads the tunnel's token
//! and changes none of its rules.

use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tokio::{net::TcpStream, time::timeout};

use super::domains::fetch;

/// Where `cloudflared` puts its status page: the first of these that is free.
const PORTS: std::ops::RangeInclusive<u16> = 20241..=20245;
/// The status page is on this server, so it answers at once or not at all.
const STEP: Duration = Duration::from_secs(1);
/// How long what it said counts as now.
const FRESH: Duration = Duration::from_secs(4);
const MAX_PAGE: usize = 2 * 1024 * 1024;
/// The account the official `cloudflared` image runs as.
const NONROOT: u32 = 65532;

/// The tunnel, as its client says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tunnel {
    pub id: String,
    /// It is connected to Cloudflare now.
    pub connected: bool,
    /// Where names without a rule of their own go, such as
    /// `http_status:404`; empty: the client did not say.
    pub others: String,
    /// They go to RAST's listener for apps.
    pub passes: bool,
    /// Its rules are kept in Cloudflare's dashboard, not in a file here.
    pub dashboard: bool,
    #[serde(skip)]
    pub rules: Vec<Rule>,
}

/// What the tunnel does with a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// `shop.example.com` or `*.example.com`.
    pub host: String,
    pub service: String,
    /// It leads to RAST's listener for apps.
    pub here: bool,
}

impl Tunnel {
    /// Where a rule of its own sends this name, when that is not RAST.
    pub fn elsewhere(&self, name: &str) -> Option<String> {
        let rule = self.rules.iter().find(|rule| covers(&rule.host, name))?;
        (!rule.here).then(|| rule.service.clone())
    }

    /// The names it has rules for, without the `*.` of those for many.
    pub fn names(&self) -> BTreeSet<String> {
        self.rules
            .iter()
            .map(|rule| rule.host.strip_prefix("*.").unwrap_or(&rule.host))
            .map(str::to_string)
            .collect()
    }
}

/// Whether a rule's host takes `name`, as `cloudflared` compares them.
fn covers(host: &str, name: &str) -> bool {
    host == name
        || host
            .strip_prefix('*')
            .is_some_and(|rest| rest.starts_with('.') && name.ends_with(rest))
}

/// Whether a rule's service is RAST's listener for apps.
fn leads_here(service: &str, listen: Option<SocketAddr>) -> bool {
    let (Some(listen), Ok(uri)) = (listen, service.parse::<axum::http::Uri>()) else {
        return false;
    };
    if uri.scheme_str() != Some("http") || uri.port_u16().unwrap_or(80) != listen.port() {
        return false;
    }
    let host = uri.host().unwrap_or_default();
    let ip: Option<IpAddr> = host.trim_matches(['[', ']']).parse().ok();
    if listen.ip().is_unspecified() || listen.ip().is_loopback() {
        // Any address of this server reaches a listener on all of them.
        return host == "localhost"
            || ip.is_some_and(|ip| ip.is_loopback() || listen.ip().is_unspecified());
    }
    ip == Some(listen.ip())
}

/// What RAST knows of the tunnel, asked again when it is older than
/// [`FRESH`].
pub struct Watch {
    /// Where to look; tests look at a page of their own, or nowhere.
    pages: Mutex<Pages>,
    seen: tokio::sync::Mutex<Option<(Instant, Option<Tunnel>)>>,
}

#[derive(Clone)]
enum Pages {
    /// [`PORTS`], where a system account listens.
    Usual,
    These(Vec<u16>),
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            pages: Mutex::new(Pages::Usual),
            seen: tokio::sync::Mutex::new(None),
        }
    }
}

impl Watch {
    /// Look at these ports of loopback only, whoever listens there: for
    /// tests, which have a page of their own or none.
    pub fn only(&self, ports: &[u16]) {
        *self.pages.lock().unwrap_or_else(|e| e.into_inner()) = Pages::These(ports.to_vec());
        if let Ok(mut seen) = self.seen.try_lock() {
            *seen = None;
        }
    }

    /// The tunnel that runs here now.
    pub async fn now(&self, listen: Option<SocketAddr>) -> Option<Tunnel> {
        let mut seen = self.seen.lock().await;
        if let Some((at, tunnel)) = seen.as_ref() {
            if at.elapsed() < FRESH {
                return tunnel.clone();
            }
        }
        let pages = self.pages.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ports = match pages {
            Pages::These(ports) => ports,
            Pages::Usual => status_ports(
                &tokio::fs::read_to_string("/proc/net/tcp")
                    .await
                    .unwrap_or_default(),
                // SAFETY: geteuid never fails.
                unsafe { libc::geteuid() },
            ),
        };
        let mut best: Option<Tunnel> = None;
        for port in ports {
            let Some(one) = ask(port, listen).await else {
                continue;
            };
            let rank = |tunnel: &Tunnel| (tunnel.passes, tunnel.connected);
            if best.as_ref().is_none_or(|best| rank(&one) > rank(best)) {
                best = Some(one);
            }
        }
        *seen = Some((Instant::now(), best.clone()));
        best
    }
}

/// The status page's ports that root or a system account listens on, from
/// `/proc/net/tcp`: `sl local_address rem_address st tx:rx tr:when retrnsmt
/// uid …`. Another account's program there could name a tunnel of its own.
fn status_ports(tcp: &str, own: u32) -> Vec<u16> {
    let mut ports: Vec<u16> = tcp
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let port = u16::from_str_radix(fields.get(1)?.rsplit_once(':')?.1, 16).ok()?;
            let owner: u32 = fields.get(7)?.parse().ok()?;
            let system = owner == 0 || owner == NONROOT || (owner < 1000 && owner != own);
            (fields[3] == "0A" && PORTS.contains(&port) && system).then_some(port)
        })
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

async fn ask(port: u16, listen: Option<SocketAddr>) -> Option<Tunnel> {
    let get = |path: &'static str| async move {
        let work = async {
            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.ok()?;
            let page = fetch(stream, "localhost", path, MAX_PAGE).await.ok()?;
            (page.status == 200).then_some(page.text)
        };
        timeout(STEP, work).await.ok().flatten()
    };
    let diag = get("/diag/tunnel").await?;
    // A quick tunnel (`*.trycloudflare.com`) takes no names of others.
    if let Some(quick) = get("/quicktunnel").await {
        let quick: serde_json::Value = serde_json::from_str(&quick).unwrap_or_default();
        if quick["hostname"].as_str().is_some_and(|it| !it.is_empty()) {
            return None;
        }
    }
    tunnel_of(&diag, &get("/config").await.unwrap_or_default(), listen)
}

/// The tunnel in the answers of `/diag/tunnel` and `/config`.
fn tunnel_of(diag: &str, config: &str, listen: Option<SocketAddr>) -> Option<Tunnel> {
    #[derive(Deserialize)]
    struct Diag {
        #[serde(rename = "tunnelID")]
        id: String,
        #[serde(default)]
        connections: Vec<Connection>,
    }
    #[derive(Deserialize)]
    struct Connection {
        #[serde(default, rename = "isConnected")]
        connected: bool,
    }
    #[derive(Default, Deserialize)]
    struct Answer {
        /// -1: from a file or the command line here.
        #[serde(default)]
        version: i64,
        #[serde(default)]
        config: Config,
    }
    #[derive(Default, Deserialize)]
    struct Config {
        #[serde(default)]
        ingress: Vec<Ingress>,
    }
    #[derive(Deserialize)]
    struct Ingress {
        #[serde(default)]
        hostname: Option<String>,
        #[serde(default)]
        path: Option<serde_json::Value>,
        #[serde(default)]
        service: String,
    }
    let diag: Diag = serde_json::from_str(diag).ok()?;
    let id = uuid::Uuid::parse_str(&diag.id)
        .ok()
        .filter(|id| !id.is_nil())?;
    let answer: Answer = serde_json::from_str(config).unwrap_or_default();
    let whole = |rule: &Ingress| match &rule.path {
        None => true,
        Some(path) => path.is_null() || path.as_str() == Some(""),
    };
    let host = |rule: &Ingress| rule.hostname.clone().unwrap_or_default().to_lowercase();
    let any = |host: &str| host.is_empty() || host == "*";
    // A rule for a part of a name's paths leaves the rest to others.
    let (mut rules, mut others) = (Vec::new(), String::new());
    for rule in answer.config.ingress.iter().filter(|rule| whole(rule)) {
        let host = host(rule);
        if any(&host) {
            others = rule.service.clone();
            break;
        }
        rules.push(Rule {
            here: leads_here(&rule.service, listen),
            service: rule.service.clone(),
            host,
        });
    }
    Some(Tunnel {
        id: id.as_hyphenated().to_string(),
        connected: diag.connections.iter().any(|one| one.connected),
        passes: leads_here(&others, listen),
        dashboard: answer.version >= 0 && !answer.config.ingress.is_empty(),
        others,
        rules,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIAG: &str = r#"{"tunnelID":"1b2c3d4e-0000-4000-8000-123456789abc","connectorID":"888685dc-268b-412a-8159-c6765f43dd93","connections":[{"isConnected":true,"protocol":1,"edgeAddress":"198.51.100.33","index":1},{"protocol":1,"edgeAddress":"198.51.100.27"}],"icmp_sources":["192.0.2.11"]}"#;
    const CONFIG: &str = r#"{"version":-1,"config":{"ingress":[
        {"hostname":"ssh.example.com","path":null,"service":"ssh://localhost:22","Handlers":null,"originRequest":{"connectTimeout":30}},
        {"hostname":"app.example.com","path":"^/(api|ws)","service":"http://127.0.0.1:3000"},
        {"hostname":"app.example.com","path":null,"service":"http://127.0.0.1:5173"},
        {"hostname":"part.example.com","path":"^/api","service":"http://127.0.0.1:3000"},
        {"hostname":"*.other.example","path":null,"service":"http://127.0.0.1:8084"},
        {"hostname":"mine.example.com","path":null,"service":"http://localhost:8722"},
        {"hostname":"","path":null,"service":"http://127.0.0.1:8722"}
    ],"warp-routing":{}}}"#;

    fn listen() -> Option<SocketAddr> {
        Some("127.0.0.1:8722".parse().unwrap())
    }

    #[test]
    fn the_tunnel_says_which_it_is_and_what_it_hands_to_whom() {
        let tunnel = tunnel_of(DIAG, CONFIG, listen()).unwrap();
        assert_eq!(tunnel.id, "1b2c3d4e-0000-4000-8000-123456789abc");
        assert!(tunnel.connected && tunnel.passes && !tunnel.dashboard);
        assert_eq!(tunnel.others, "http://127.0.0.1:8722");
        let to = |name: &str| tunnel.elsewhere(name);
        assert_eq!(to("ssh.example.com").as_deref(), Some("ssh://localhost:22"));
        // The rule for all of its paths, not the one for a part of them.
        assert_eq!(
            to("app.example.com").as_deref(),
            Some("http://127.0.0.1:5173")
        );
        assert_eq!(
            to("a.b.other.example").as_deref(),
            Some("http://127.0.0.1:8084")
        );
        for free in [
            "other.example",
            "another.example",
            "part.example.com",
            "mine.example.com",
            "shop.example.com",
        ] {
            assert_eq!(to(free), None, "{free}");
        }
        assert!(tunnel.names().contains("other.example"));

        // Kept in the dashboard, with the usual last rule.
        let usual = r#"{"version":7,"config":{"ingress":[{"service":"http_status:404"}]}}"#;
        let tunnel = tunnel_of(DIAG, usual, listen()).unwrap();
        assert!(tunnel.dashboard && !tunnel.passes);
        assert_eq!(tunnel.others, "http_status:404");
        // An answer that is none: the ID is still known.
        let tunnel = tunnel_of(DIAG, "", listen()).unwrap();
        assert!(!tunnel.dashboard && !tunnel.passes && tunnel.others.is_empty());
        assert!(tunnel_of("<html>", CONFIG, listen()).is_none());
        let none = r#"{"tunnelID":"00000000-0000-0000-0000-000000000000"}"#;
        assert!(tunnel_of(none, CONFIG, listen()).is_none());
    }

    #[test]
    fn a_rule_leads_to_rast_by_any_name_of_this_server() {
        for here in [
            "http://127.0.0.1:8722",
            "http://localhost:8722",
            "http://[::1]:8722",
            "http://127.0.0.1:8722/",
        ] {
            assert!(leads_here(here, listen()), "{here}");
        }
        for other in [
            "https://127.0.0.1:8722",
            "http://127.0.0.1:8721",
            "http://127.0.0.1",
            "http://192.0.2.4:8722",
            "http_status:404",
            "",
        ] {
            assert!(!leads_here(other, listen()), "{other}");
        }
        let all = Some("0.0.0.0:8722".parse().unwrap());
        assert!(leads_here("http://192.0.2.4:8722", all));
        let one = Some("192.0.2.4:8722".parse().unwrap());
        assert!(leads_here("http://192.0.2.4:8722", one));
        assert!(!leads_here("http://127.0.0.1:8722", one));
        assert!(!leads_here("http://127.0.0.1:8722", None));
    }

    #[test]
    fn only_a_system_accounts_status_page_is_read() {
        let line = |address: &str, state: &str, uid: u32| {
            format!("   0: {address} 00000000:0000 {state} 00000000:00000000 00:00000000 00000000 {uid:>5}        0 1 1 0000000000000000 100 0 0 10 0\n")
        };
        let head = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let table = |lines: &[String]| format!("{head}{}", lines.concat());
        // 20241 is 4F11.
        let root = table(&[line("0100007F:4F11", "0A", 0)]);
        assert_eq!(status_ports(&root, 993), [20241]);
        let image = table(&[line("00000000:4F12", "0A", NONROOT)]);
        assert_eq!(status_ports(&image, 993), [20242]);
        for (other, own) in [
            (line("0100007F:4F11", "0A", 1000), 993),
            // RAST's own account, which runs other people's programs too.
            (line("0100007F:4F11", "0A", 993), 993),
            // A connection, and another port.
            (line("0100007F:4F11", "01", 0), 993),
            (line("0100007F:2211", "0A", 0), 993),
        ] {
            assert!(status_ports(&table(&[other]), own).is_empty());
        }
        assert!(status_ports("", 0).is_empty());
    }

    #[tokio::test]
    async fn the_status_page_is_asked_once_in_a_while() {
        use axum::routing::get;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new()
            .route(
                "/diag/tunnel",
                get(move || async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    DIAG
                }),
            )
            .route("/quicktunnel", get(|| async { r#"{"hostname":""}"# }))
            .route("/config", get(|| async { CONFIG }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let watch = Watch::default();
        watch.only(&[]);
        assert_eq!(watch.now(listen()).await, None);
        // Nothing listens on the first.
        watch.only(&[1, port]);
        let tunnel = watch.now(listen()).await.unwrap();
        assert!(tunnel.passes && tunnel.connected);
        assert_eq!(watch.now(listen()).await, Some(tunnel));
        assert_eq!(asked.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_quick_tunnel_is_none_of_ours() {
        use axum::routing::get;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new()
            .route("/diag/tunnel", get(|| async { DIAG }))
            .route(
                "/quicktunnel",
                get(|| async { r#"{"hostname":"some-words.trycloudflare.com"}"# }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert_eq!(ask(port, listen()).await, None);
    }
}

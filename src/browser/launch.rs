//! Starting one Chrome: a transient systemd unit started through the root
//! helper, as a system user of its own for the account (`DynamicUser`), with
//! its profile in `/var/lib/private/rast-browser/<tag>` (root only), the
//! public-only proxy as its only network, RAST's private folders hidden, and
//! DevTools on a pipe to RAST (`StandardInput/Output` connect to a socket
//! RAST listens on).

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::net::{UnixListener, UnixStream};

use crate::terminal::{TerminalClient, TerminalError};

/// How long Chrome may take to connect.
const START_TIMEOUT: Duration = Duration::from_secs(25);

/// Where Chrome is looked for.
const CHROMES: &[&str] = &[
    "/opt/google/chrome/chrome",
    "/usr/lib/chromium/chromium",
    "/usr/lib/chromium-browser/chromium-browser",
];

/// Places of the server no page and no Chrome process may see, besides
/// RAST's own folders.
const HIDDEN: &[&str] = &[
    "/etc/rast",
    "/etc/cloudflared",
    "/etc/netplan",
    "/etc/NetworkManager/system-connections",
    "/etc/ssh",
    "/etc/ssl/private",
    "/etc/wireguard",
    "/etc/letsencrypt",
    "/etc/sudoers",
    "/etc/sudoers.d",
    "/etc/shadow",
    "/etc/shadow-",
    "/etc/gshadow",
    "/etc/gshadow-",
    "/etc/security/opasswd",
    "/root",
    "/home",
    "/run/user",
    "/run/rast",
    "/run/rast-terminal",
    "/run/docker.sock",
    "/var/run/docker.sock",
    "/run/containerd",
    "/var/lib/docker",
    "/var/lib/containerd",
    "/var/lib/rast",
    "/var/backups",
    "/var/spool/cron",
    "/sys/firmware",
];

/// Inside the unit: where the account's downloads land and its chosen
/// uploads are read from.
pub const DOWNLOADS_IN_UNIT: &str = "/tmp/rast/downloads";
pub const UPLOADS_IN_UNIT: &str = "/tmp/rast/uploads";

/// The Chrome on this server, if any.
pub fn find_chrome() -> Option<&'static str> {
    CHROMES.iter().copied().find(|path| {
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Chrome's user agent without "Headless" (sites turn that away) for its
/// major version.
pub fn user_agent(major: &str) -> String {
    format!(
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36"
    )
}

/// The major version in Chrome's product name (`HeadlessChrome/158.0.8127.36`).
pub fn major_version(product: &str) -> String {
    product
        .rsplit('/')
        .next()
        .and_then(|v| v.split('.').next())
        .filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or("140")
        .to_string()
}

/// One browser's start.
pub struct Launch {
    pub chrome: String,
    /// `rast-browser-u5-1a2b3c4d`.
    pub unit: String,
    /// The unit's own system user, `rast-browser-u5`.
    pub system_user: String,
    /// `rast-browser/u5` for a kept profile; `None` for a private window.
    pub state_dir: Option<String>,
    pub socket: PathBuf,
    pub downloads: PathBuf,
    pub uploads: PathBuf,
    pub proxy_port: u16,
    pub hidden: Vec<PathBuf>,
    pub language: String,
    pub memory: &'static str,
    pub lifetime_secs: u64,
}

/// The places hidden from Chrome: the list above and RAST's own folders.
pub fn hidden_paths(config: &crate::config::Config) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = HIDDEN.iter().map(PathBuf::from).collect();
    out.extend(crate::apphost::host_api::private_paths(config));
    out.sort();
    out.dedup();
    out
}

/// Text safe inside a unit property and a shell word.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && !text.chars().any(|c| {
            matches!(c, '"' | '\\' | '\'' | ':' | '%' | '$') || c.is_control() || c.is_whitespace()
        })
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The root script that starts Chrome in its unit.
pub fn script(launch: &Launch) -> Result<String, String> {
    let socket = launch.socket.to_string_lossy();
    let downloads = launch.downloads.to_string_lossy();
    let uploads = launch.uploads.to_string_lossy();
    for text in [&*socket, &*downloads, &*uploads, &launch.chrome] {
        if !plain(text) {
            return Err("RAST's data folder has an unusual name, so the Browser stays off.".into());
        }
    }
    let name_ok = |name: &str| {
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/'))
    };
    if !name_ok(&launch.unit)
        || !name_ok(&launch.system_user)
        || launch.state_dir.as_deref().is_some_and(|d| !name_ok(d))
    {
        return Err("the browser's unit name is not valid".into());
    }
    let mut args: Vec<String> = [
        "--quiet",
        "--collect",
        "--service-type=exec",
        "--expand-environment=no",
        "--property=DynamicUser=yes",
        "--property=ProtectSystem=strict",
        "--property=ProtectHome=yes",
        "--property=PrivateTmp=yes",
        "--property=PrivateDevices=yes",
        "--property=ProtectKernelTunables=yes",
        "--property=ProtectKernelModules=yes",
        "--property=ProtectKernelLogs=yes",
        "--property=ProtectControlGroups=yes",
        "--property=ProtectClock=yes",
        "--property=ProtectHostname=yes",
        "--property=ProtectProc=invisible",
        "--property=NoNewPrivileges=yes",
        "--property=RestrictSUIDSGID=yes",
        "--property=CapabilityBoundingSet=",
        "--property=LockPersonality=yes",
        "--property=RestrictRealtime=yes",
        "--property=RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
        // Only the public-only proxy, on 127.0.0.1.
        "--property=IPAddressDeny=any",
        "--property=IPAddressAllow=127.0.0.1/32",
        "--property=TasksMax=1024",
        "--property=TimeoutStopSec=5",
        "--property=CPUWeight=50",
        "--property=WorkingDirectory=/tmp",
        "--property=Environment=HOME=/tmp LANG=C.UTF-8",
        "--property=UMask=0022",
        "--property=StandardError=null",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(format!("--unit={}", launch.unit));
    args.push("--description=RAST Browser".into());
    args.push(format!("--property=User={}", launch.system_user));
    if let Some(dir) = &launch.state_dir {
        args.push(format!("--property=StateDirectory={dir}"));
        args.push("--property=StateDirectoryMode=0700".into());
    }
    args.push(format!("--property=MemoryMax={}", launch.memory));
    args.push(format!("--property=RuntimeMaxSec={}", launch.lifetime_secs));
    // One connection for both directions (systemd connects to the socket).
    args.push(format!("--property=StandardInput=file:{socket}"));
    args.push(format!("--property=StandardOutput=file:{socket}"));
    args.push(format!(
        "--property=BindPaths={downloads}:{DOWNLOADS_IN_UNIT}"
    ));
    args.push(format!(
        "--property=BindReadOnlyPaths={uploads}:{UPLOADS_IN_UNIT}"
    ));
    for path in &launch.hidden {
        let text = path.to_string_lossy();
        if text
            .chars()
            .any(|c| c == '"' || c == '\\' || c.is_control())
        {
            return Err(
                "a server folder RAST hides has an unusual name, so the Browser stays off.".into(),
            );
        }
        args.push(format!("--property=InaccessiblePaths=\"-{text}\""));
    }
    let profile = match &launch.state_dir {
        Some(dir) => format!("/var/lib/{dir}/profile"),
        None => "/tmp/profile".into(),
    };
    let chrome_args: Vec<String> = vec![
        launch.chrome.clone(),
        "--headless=new".into(),
        "--remote-debugging-pipe".into(),
        format!("--user-data-dir={profile}"),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-dev-shm-usage".into(),
        "--disable-quic".into(),
        format!("--proxy-server=http://127.0.0.1:{}", launch.proxy_port),
        "--proxy-bypass-list=<-loopback>".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--disable-sync".into(),
        "--disable-extensions".into(),
        "--disable-default-apps".into(),
        "--disable-features=Translate,MediaRouter,OptimizationHints".into(),
        "--no-pings".into(),
        "--mute-audio".into(),
        "--password-store=basic".into(),
        "--disk-cache-size=268435456".into(),
        format!("--lang={}", launch.language),
        format!("--accept-lang={}", launch.language),
        "--window-size=1280,800".into(),
    ];
    let chrome_line: Vec<String> = chrome_args.iter().map(|a| quote(a)).collect();
    // DevTools on fds 3 (in) and 4 (out): both the socket systemd connected.
    // Its version is read in its own unit (RAST's own service may not run
    // Chrome at all), for a user agent without "Headless".
    let agent = user_agent("${v:-140}");
    let inner = format!(
        "v=$({} --version </dev/null 2>/dev/null | grep -o '[0-9][0-9]*' | head -n 1); exec 3<&0 4>&1 </dev/null >/dev/null; exec {} \"--user-agent={agent}\" about:blank",
        quote(&launch.chrome),
        chrome_line.join(" ")
    );
    args.extend(
        ["--", "/bin/bash", "--noprofile", "--norc", "-c"]
            .iter()
            .map(|s| s.to_string()),
    );
    args.push(inner);
    let quoted: Vec<String> = args.iter().map(|a| quote(a)).collect();
    Ok(format!("exec systemd-run {}", quoted.join(" ")))
}

/// What the root helper's refusal means for the person.
pub fn helper_message(error: TerminalError) -> String {
    match error {
        TerminalError::Off => "The Browser needs RAST's root helper, which is off on this server. An administrator turns it on with `sudo rast terminal enable`.".into(),
        TerminalError::Refused { message, .. } => format!("The browser did not start: {message}"),
        TerminalError::Io(message) => format!("RAST's root helper is not answering: {message}"),
    }
}

/// Start Chrome and wait for its DevTools connection.
pub async fn start(launch: &Launch, user_id: i64, user_name: &str) -> Result<UnixStream, String> {
    let script = script(launch)?;
    let _ = std::fs::remove_file(&launch.socket);
    let listener = UnixListener::bind(&launch.socket)
        .map_err(|e| format!("the browser did not start: {e}"))?;
    let _ = std::fs::set_permissions(&launch.socket, std::fs::Permissions::from_mode(0o600));
    let cleanup = |socket: &Path| {
        let _ = std::fs::remove_file(socket);
    };
    let output = match TerminalClient::default()
        .run(user_id, user_name, &script, 30)
        .await
    {
        Ok(output) => output,
        Err(error) => {
            cleanup(&launch.socket);
            return Err(helper_message(error));
        }
    };
    if output.exit_code != Some(0) {
        cleanup(&launch.socket);
        let said = if output.stderr.trim().is_empty() {
            output.stdout.trim()
        } else {
            output.stderr.trim()
        };
        let said: String = said.chars().take(300).collect();
        return Err(format!("The browser did not start: {said}"));
    }
    let accepted = tokio::time::timeout(START_TIMEOUT, listener.accept()).await;
    cleanup(&launch.socket);
    match accepted {
        Ok(Ok((stream, _))) => Ok(stream),
        Ok(Err(e)) => Err(format!("The browser did not start: {e}")),
        Err(_) => Err("The browser did not start in time.".into()),
    }
}

/// The root script that removes an account's kept profile (its browser
/// stopped first).
pub fn clear_script(tag: &str) -> Result<String, String> {
    if !tag.chars().all(|c| c.is_ascii_alphanumeric()) || tag.is_empty() {
        return Err("not a browser profile".into());
    }
    Ok(format!(
        "systemctl stop 'rast-browser-{tag}-*.service' 2>/dev/null; rm -rf --one-file-system /var/lib/private/rast-browser/{tag}; rm -f /var/lib/rast-browser/{tag}; true"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> Launch {
        Launch {
            chrome: "/opt/google/chrome/chrome".into(),
            unit: "rast-browser-u5-1a2b3c4d".into(),
            system_user: "rast-browser-u5".into(),
            state_dir: Some("rast-browser/u5".into()),
            socket: "/var/lib/rast/browser/u5/cdp.sock".into(),
            downloads: "/var/lib/rast/browser/u5/downloads".into(),
            uploads: "/var/lib/rast/browser/u5/uploads".into(),
            proxy_port: 41234,
            hidden: vec!["/var/lib/rast".into(), "/etc/rast".into()],
            language: "en-US".into(),
            memory: "2G",
            lifetime_secs: 43_200,
        }
    }

    #[test]
    fn chrome_runs_confined_with_only_the_proxy() {
        let script = script(&launch()).expect("script");
        for needed in [
            "DynamicUser=yes",
            "User=rast-browser-u5",
            "StateDirectory=rast-browser/u5",
            "IPAddressDeny=any",
            "IPAddressAllow=127.0.0.1/32",
            "--proxy-server=http://127.0.0.1:41234",
            "--proxy-bypass-list=<-loopback>",
            "InaccessiblePaths=\"-/var/lib/rast\"",
            "BindPaths=/var/lib/rast/browser/u5/downloads:/tmp/rast/downloads",
            "BindReadOnlyPaths=/var/lib/rast/browser/u5/uploads:/tmp/rast/uploads",
            "--user-data-dir=/var/lib/rast-browser/u5/profile",
            "CapabilityBoundingSet=",
            "NoNewPrivileges=yes",
            "Chrome/${v:-140}.0.0.0",
        ] {
            assert!(script.contains(needed), "{needed} missing from {script}");
        }
        assert!(!script.contains("Group=rast"), "never in RAST's group");
    }

    #[test]
    fn the_user_agent_names_chrome_not_headless() {
        assert_eq!(major_version("HeadlessChrome/158.0.8127.36"), "158");
        assert_eq!(major_version("weird"), "140");
        assert!(!user_agent("158").contains("Headless"));
        assert!(user_agent("158").contains("Chrome/158.0.0.0"));
    }

    #[test]
    fn a_private_window_keeps_nothing() {
        let mut private = launch();
        private.state_dir = None;
        let script = script(&private).expect("script");
        assert!(script.contains("--user-data-dir=/tmp/profile"));
        assert!(!script.contains("StateDirectory"));
    }

    #[test]
    fn unusual_paths_are_turned_down() {
        let mut odd = launch();
        odd.socket = "/var/lib/my rast/cdp.sock".into();
        assert!(script(&odd).is_err());
        let mut odd = launch();
        odd.downloads = "/var/lib/rast:x/downloads".into();
        assert!(script(&odd).is_err());
        assert!(clear_script("u5")
            .unwrap()
            .contains("/var/lib/private/rast-browser/u5;"));
        assert!(clear_script("../x").is_err());
    }
}
